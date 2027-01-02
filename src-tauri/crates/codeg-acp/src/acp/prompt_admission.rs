//! Prompt admission (plan §7.3): the stage every prompt, steer and pulled
//! feedback note passes through before anything about it changes state — the
//! extensions' `prompt.before` hooks, and what is kept when what they let
//! through is not consumed.
//!
//! # Where it runs
//!
//! The seams that call into this module are opened in the hot files and do
//! nothing else:
//!
//! - every `ConnectionManager` prompt entry point, after the cheap argument
//!   checks and **before** the prompt lock, a rewind, linking or creating the
//!   conversation row, marking it `InProgress` and projecting the display copy
//!   ([`admit_prompt`]). The linked send path does all of those before
//!   `send_prompt_inner`, so admission cannot live there;
//! - `submit_feedback_for_turn`, before the steer precheck and before a pull
//!   note is queued ([`admit_prompt`] with [`PromptKind::Steer`] /
//!   [`PromptKind::Feedback`]); a pull note's admission is then kept
//!   ([`retain_pending_feedback`]);
//! - the delegation listener, between reading the pending notes and writing
//!   them to the agent ([`recheck_pending_feedback`]);
//! - the connection loop's two wire assemblies, which attach the frames an
//!   admission produced ([`agent_bound_suffix`], [`steer_wire_blocks`]).
//!
//! Every seam first asks [`enabled`] — synchronous, no lock — and while
//! extensions are off takes exactly the path it took before they existed: no
//! input built, no extra lock, no extra `.await`. A send asks
//! [`admits_prompts`] instead, and takes that path too while no extension
//! takes part in `prompt.before`. That is also why a rerouted prompt can
//! only carry a handle while one does: without an admission there is
//! nothing to keep.
//!
//! # The flow X2 implements
//!
//! 1. [`admit_prompt`] builds the `prompt.before` input from the draft, runs
//!    the chain through `ext_bridge::current().hooks` without holding any
//!    lock, and applies the merged result: the four parts plan §7.3 names
//!    ([`PromptAdmission`]: approved visible blocks, hidden frames, display
//!    copy, rewrite metadata) plus the chain's dependencies and trace. A deny
//!    returns [`AdmissionDecision::Deny`] and the caller returns before
//!    changing anything.
//! 2. The caller takes the prompt lock and re-checks [`still_current`]; a
//!    revoked activation means the result is void — let go of the lock and
//!    admit again ([`readmit`]).
//! 3. The result is used inside the revocation gate ([`commit_admitted`]),
//!    whose effect is synchronous — so the `send_prompt_inner` invariant
//!    holds: nothing awaits between setting `turn_in_flight` and the enqueue.
//! 4. Admitted but not consumed — a turn took the connection first, a steer
//!    found no turn (adapter `promptRequired`, the loop's idle arm, a turn
//!    change), any other way back — the admission is kept under a one-shot
//!    [`PromptHandle`] ([`reroute_prompt`], [`reroute_feedback`]). Sending the
//!    handle later ([`resolve_prompt_handle`]) uses the kept result while every
//!    activation is unchanged and re-admits the kept original otherwise.
//! 5. A rewritten prompt gets a send id: a `send-ref v1` frame beside its
//!    extension context frames, a `prompt_rewrites` row
//!    ([`record_prompt_rewrite`]) and an [`AcpEvent::PromptRewritten`]
//!    ([`rewrite_event`]) next to its `UserMessage`.
//!
//! # Decided on the way (`ext-coord/plan/deltas.md`)
//!
//! - **D6**: a steer's and a pulled note's text is scrubbed of the reserved
//!   route separator too (`agent_mentions::strip_route_separator_from_prompt`)
//!   — today only the two prompt ingresses scrub it — so that a byte-exact
//!   frame can still only be one Codeg appended. Admission does it for both,
//!   before the hooks see the text, and again on what the hooks produced.
//! - **D12**: the order on the wire is: the visible blocks → the agent route
//!   frame → the assistant route frame → the `extension-context` frames → the
//!   `send-ref` frame → `internal_suffix` (an assistant brief, a receipt's
//!   operation frame), unchanged and last. [`agent_bound_suffix`] puts the
//!   admission's frames ahead of the suffix; the admission lists its
//!   `extension-context` frames before its `send-ref` frame. A steer carries
//!   no route frames and no suffix: its frames follow its blocks.
//! - **D4**: the `UserMessage` / `UserPromptSent` events name an extension's
//!   prompt by its origin ([`PromptSource::event_origin`]); every other send's
//!   events are unchanged.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use codeg_extension::gate::{InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::hooks::{
    ExtensionHooks, ExtensionText, HookAction, HookDeps, HookTraceEntry, PromptAttachment,
    PromptAttachmentKind, PromptBeforeInput, PromptHookResult, MAX_EXTENSION_CONTEXT_BYTES,
};
use codeg_extension::{ActivationRef, ExtError, InstanceId};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ActiveValue::Set, ColumnTrait, DatabaseConnection,
    EntityTrait, QueryFilter, QueryOrder,
};
use sha2::{Digest, Sha256};

use crate::acp::agent_mentions::{self, strip_route_separator_from_prompt, ROUTE_FRAME_SEPARATOR};
use crate::acp::error::AcpError;
use crate::acp::feedback::{FeedbackStatus, PendingFeedback};
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{
    AcpEvent, PromptDenial, PromptDisplayCopy, PromptHandle, PromptInputBlock, PromptReroute,
    UserMessageBlock,
};
use crate::models::agent::AgentType;
use crate::models::message::{ContentBlock, MessageTurn, TurnRole};
use crate::moves::without_handoff;

pub use codeg_extension::hooks::{Origin, PromptKind};

/// How long a one-shot handle's kept original and admission live when nothing
/// sends or releases it (a queue row closed with its window, a caller that
/// read a reroute as `TurnInProgress`). The composer resends a queued row as
/// soon as the turn ends, so a day only bounds what is never coming back.
pub const PROMPT_HANDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// How many times one send re-admits because an activation its admission
/// depended on changed before it took the prompt lock. Each round is a whole
/// chain; past this the extensions are being reloaded in a loop and the send
/// fails rather than spin.
pub const MAX_READMISSIONS: usize = 3;

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// Where a prompt or note comes from, for its admission: the `origin` its
/// `prompt.before` input carries, and the handles of earlier admissions it
/// takes the place of.
///
/// Every `ConnectionManager` prompt entry point takes one (or fixes it, where
/// only one kind of caller uses it). The constructors keep the callers from
/// spelling out the wire enum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSource {
    origin: Option<Origin>,
    supersedes: Vec<PromptHandle>,
    going_on: bool,
    by_client: bool,
    between_agents: bool,
}

impl PromptSource {
    fn of(origin: Origin) -> Self {
        Self {
            origin: Some(origin),
            supersedes: Vec::new(),
            going_on: false,
            by_client: false,
            between_agents: false,
        }
    }

    /// A person, in a Codeg window or the web UI.
    pub fn user() -> Self {
        Self::of(Origin::User)
    }

    /// An automation run.
    pub fn automation() -> Self {
        Self::of(Origin::Automation)
    }

    /// A board task: its launch, its compaction, its guidance.
    pub fn task() -> Self {
        Self::of(Origin::Task)
    }

    /// An IM chat channel.
    pub fn chat_channel() -> Self {
        Self::of(Origin::ChatChannel)
    }

    /// The personal assistant: its own session, a dispatch, a follow-up, a
    /// guidance.
    pub fn assistant() -> Self {
        Self::of(Origin::Assistant)
    }

    /// Another agent session delegating work.
    pub fn delegation() -> Self {
        Self::of(Origin::Delegation)
    }

    /// A message between agents, or Codeg's word to one (`acp::collab`): nobody
    /// typed it. `asks`: it asks for work, which extensions may refuse like
    /// any other; one that only tells is for no hook to keep back.
    pub(crate) fn between_agents(asks: bool) -> Self {
        let source = if asks {
            Self::delegation()
        } else {
            Self::internal()
        };
        Self {
            between_agents: true,
            ..source
        }
    }

    pub(crate) fn is_between_agents(&self) -> bool {
        self.between_agents
    }

    /// A headless `codeg-cli run`.
    pub fn cli() -> Self {
        Self::of(Origin::Cli)
    }

    /// An extension, through the host API (plan §6.2 "调用者身份").
    pub fn extension(instance: InstanceId) -> Self {
        Self::of(Origin::Extension { instance })
    }

    /// A prompt Codeg writes for itself on a hidden one-shot session
    /// (`acp::one_shot`: a commit message, a PR text). No hook sees it.
    pub fn internal() -> Self {
        Self {
            origin: None,
            supersedes: Vec::new(),
            going_on: false,
            by_client: false,
            between_agents: false,
        }
    }

    /// The same source, sent in place of the not-consumed admissions behind
    /// `handles`: a rerouted steer the caller re-composed into this prompt (a
    /// board guidance, an assistant's guidance sent as the next turn).
    /// Admitting this send releases them; their kept originals are not used.
    #[must_use]
    pub fn superseding(mut self, handles: impl IntoIterator<Item = PromptHandle>) -> Self {
        self.supersedes.extend(handles);
        self
    }

    /// The same source, telling a conversation that stopped to go on
    /// (`sources::stops`): not a new message, so it goes out on the source the
    /// conversation is on.
    #[must_use]
    pub fn going_on(mut self) -> Self {
        self.going_on = true;
        self
    }

    pub fn goes_on(&self) -> bool {
        self.going_on
    }

    /// The same source, for the message a client sends: what becomes of it goes on
    /// record under the id the client gave it (`acp::send_requests`).
    #[must_use]
    pub(crate) fn by_client(mut self) -> Self {
        self.by_client = true;
        self
    }

    pub(crate) fn is_by_client(&self) -> bool {
        self.by_client
    }

    /// The `origin` of the `prompt.before` input; `None` for a source no hook
    /// sees ([`Self::internal`]).
    pub fn origin(&self) -> Option<&Origin> {
        self.origin.as_ref()
    }

    /// The handles this send takes the place of.
    pub fn supersedes(&self) -> &[PromptHandle] {
        &self.supersedes
    }

    /// Whether admission runs for this source at all.
    pub fn is_admitted(&self) -> bool {
        self.origin.is_some()
    }

    /// Whether an extension sent it through the host API. Such a prompt is
    /// never kept under a handle: nobody queues it, and the extension is told
    /// the connection is busy instead.
    pub fn is_extension(&self) -> bool {
        matches!(self.origin, Some(Origin::Extension { .. }))
    }

    /// The origin the send's `UserMessage` and `UserPromptSent` events carry
    /// (deltas D4): an extension's, so every viewer can tell which extension
    /// sent it; `None` for every other source, whose events stay as they were.
    pub fn event_origin(&self) -> Option<Origin> {
        match &self.origin {
            Some(origin @ Origin::Extension { .. }) => Some(origin.clone()),
            _ => None,
        }
    }

    /// The source as an admission keeps it: who sent it, without the handles
    /// this one send released, and whether it goes on record.
    fn kept(&self) -> Self {
        Self {
            origin: self.origin.clone(),
            supersedes: Vec::new(),
            going_on: self.going_on,
            by_client: false,
            between_agents: self.between_agents,
        }
    }
}

/// What a seam asks admission about.
#[derive(Debug, Clone, Copy)]
pub struct PromptAdmissionRequest<'a> {
    /// The connection the send goes out on.
    pub conn_id: &'a str,
    /// A prompt, a steer, or a pulled note.
    pub kind: PromptKind,
    /// Who sends it.
    pub source: &'a PromptSource,
    /// The draft as the caller hands it over; uploaded images are still
    /// `file://` markers (hydration runs after admission). Admission scrubs the
    /// route separator itself (deltas D6), so an unscrubbed draft is fine.
    pub blocks: &'a [PromptInputBlock],
    /// The folder the caller names, if any (the connection's own wins).
    pub folder_id: Option<i32>,
    /// The conversation row the caller names, if any (the connection's bound
    /// row wins).
    pub conversation_id: Option<i32>,
}

/// Where a send was admitted: what its `prompt.before` input named, kept so a
/// re-admission (a revoked activation, a handle, a pulled note) asks the same
/// question again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AdmissionContext {
    /// The agent's wire id (`claude_code`, `custom:goose`).
    agent: String,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    /// The connection's stop count (`SessionState::admission_cancels`) when
    /// this send attempt began: a stop since then voids it (plan §7.1,
    /// §7.3; [`stopped_since_admitted`]). Carried through a re-admission
    /// within the same attempt. `None` for a send no admission tracked
    /// ([`PromptAdmission::unchanged`]).
    stops: Option<u64>,
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/// What admission let through: the four parts plan §7.3 names, and what the
/// revocation gate needs to use them.
#[derive(Debug, Clone)]
pub struct PromptAdmission {
    /// The approved visible blocks: what goes to the agent ahead of the
    /// internal suffix, what the conversation row, the broadcast, the ledger
    /// and the title seed see.
    pub visible: Vec<PromptInputBlock>,
    /// The hidden blocks: one `extension-context v1` frame per contributing
    /// extension, and a `send-ref v1` frame when the visible prompt was
    /// rewritten. Rides `ConnectionCommand::{Prompt, Steer}::extension_frames`.
    pub extension_frames: Vec<PromptInputBlock>,
    /// What the person is shown: the projection of [`Self::visible`].
    pub display: PromptDisplayCopy,
    /// Set when an extension changed what the person sees.
    pub rewrite: Option<PromptRewrite>,
    /// The activations the result depends on (empty: no extension took part).
    pub deps: HookDeps,
    /// What each extension did, for the conversation's activity record.
    pub trace: Vec<HookTraceEntry>,
    /// The draft as it came in (scrubbed of the route separator), kept for
    /// re-admission.
    pub original: Vec<PromptInputBlock>,
    /// Who sent it (without the handles it released).
    pub source: PromptSource,
    /// What it was admitted as.
    pub kind: PromptKind,
    /// What its `prompt.before` input named.
    context: AdmissionContext,
}

impl PromptAdmission {
    /// The send as it came in: what admission comes to when no extension
    /// took part.
    pub fn unchanged(blocks: &[PromptInputBlock]) -> Self {
        Self {
            visible: blocks.to_vec(),
            extension_frames: Vec::new(),
            display: PromptDisplayCopy::of_blocks(blocks),
            rewrite: None,
            deps: HookDeps::new(),
            trace: Vec::new(),
            original: blocks.to_vec(),
            source: PromptSource::internal(),
            kind: PromptKind::Prompt,
            context: AdmissionContext::default(),
        }
    }

    /// Whether the send goes out exactly as it came in.
    pub fn is_unchanged(&self) -> bool {
        self.rewrite.is_none() && self.extension_frames.is_empty() && self.visible == self.original
    }

    /// The approved visible blocks and the hidden frames, for the send.
    pub fn into_send_parts(self) -> (Vec<PromptInputBlock>, Vec<PromptInputBlock>) {
        (self.visible, self.extension_frames)
    }

    /// The conversation it was admitted for, as far as admission knew.
    pub fn conversation_id(&self) -> Option<i32> {
        self.context.conversation_id
    }
}

/// What a queued prompt carries besides its blocks because of admission:
/// `ConnectionCommand::Prompt::{extension_frames, origin}`. `Default` is a
/// prompt no extension touched — the command every send queued before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptExtras {
    /// See [`PromptAdmission::extension_frames`].
    pub extension_frames: Vec<PromptInputBlock>,
    /// See [`PromptSource::event_origin`].
    pub origin: Option<Origin>,
    /// The delivery it is, of `acp::collab`'s.
    pub delivery: Option<String>,
}

/// What admission decided.
// One per send, moved straight into its use: boxing the admission would buy
// nothing but an allocation per prompt.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum AdmissionDecision {
    /// Let through, possibly changed.
    Admit(PromptAdmission),
    /// Refused; nothing was changed and nothing is to be.
    Deny(PromptDenial),
}

/// A rewritten prompt's record (plan §7.3 "显示"): what its
/// `prompt_rewritten` event, its `send-ref v1` frame and its `prompt_rewrites`
/// row carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRewrite {
    /// Host-generated; ASCII letters, digits and `-`, at most
    /// `agent_mentions::MAX_SEND_ID_CHARS`.
    pub send_id: String,
    /// The rewriting extension instances, in chain order.
    pub extensions: Vec<InstanceId>,
    /// SHA-256 (lowercase hex) of the rewritten visible text: the visible text
    /// blocks joined with a blank line. Checks a reloaded turn, never finds it.
    pub rewritten_text_sha256: String,
    /// The person's own text, joined the same way.
    pub original_text: String,
}

/// One row of `prompt_rewrites`, as the read and write entry points take and
/// give it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRewriteRecord {
    pub conversation_id: i32,
    pub send_id: String,
    pub rewritten_text_sha256: String,
    pub original_text: String,
    /// The whole original draft, kept only when it carried attachments
    /// (uploaded images as their markers, never their bytes).
    pub original_blocks: Option<Vec<PromptInputBlock>>,
    pub extensions: Vec<InstanceId>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// What a one-shot handle keeps: the original, the admission, and what they
/// are bound to.
#[derive(Debug, Clone)]
pub struct RetainedPrompt {
    pub handle: PromptHandle,
    /// The connection it was admitted on; a send by handle on another
    /// connection of the same conversation re-admits.
    pub conn_id: String,
    /// The conversation it is bound to; a send for another one is refused.
    pub conversation_id: Option<i32>,
    pub kind: PromptKind,
    pub source: PromptSource,
    /// The draft as the person wrote it.
    pub original: Vec<PromptInputBlock>,
    /// The admission that let it through.
    pub admission: PromptAdmission,
    pub retained_at: Instant,
}

/// Why admission or a handle could not be used.
#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    #[error(transparent)]
    Ext(#[from] ExtError),
    #[error(transparent)]
    Acp(#[from] AcpError),
    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),
    /// Unknown, already used, expired, or bound to another conversation.
    #[error("prompt handle rejected: {0}")]
    HandleRejected(String),
    /// An activation the admission depended on was revoked between the
    /// re-check and the use (the revocation gate's commit refused it):
    /// nothing was used, nothing was sent.
    #[error("{0}")]
    Revoked(String),
}

impl From<AdmissionError> for AcpError {
    fn from(error: AdmissionError) -> Self {
        match error {
            AdmissionError::Acp(error) => error,
            AdmissionError::HandleRejected(why) => AcpError::PromptHandleRejected(why),
            AdmissionError::Ext(error) => AcpError::protocol(error.to_string()),
            AdmissionError::Db(error) => AcpError::protocol(error.to_string()),
            AdmissionError::Revoked(why) => AcpError::protocol(why),
        }
    }
}

// ---------------------------------------------------------------------------
// The gate every seam asks first
// ---------------------------------------------------------------------------

/// Whether admission runs at all: the experimental "extensions" switch, as
/// the injected hooks report it. Synchronous and lock-free (plan §7.1); every
/// seam asks it before building anything, and while it is `false` takes its
/// original path.
///
/// With no bridge installed this answers `false` from
/// [`ext_bridge::is_installed`](crate::acp::ext_bridge::is_installed) alone
/// and never reaches `ext_bridge::current()`: that would lazily build the
/// empty bridge through a `OnceLock`, and the first concurrent callers could
/// wait on that initialisation — a blocking point the "extensions off" path
/// must not gain.
pub fn enabled() -> bool {
    if !crate::acp::ext_bridge::is_installed() {
        return false;
    }
    crate::acp::ext_bridge::current().hooks.enabled()
}

/// Whether a send is admitted at all: [`enabled`], and some extension may
/// take part in `prompt.before` now (`ExtensionHooks::handles`, plan §7.1).
/// Every send entry point asks it before building anything. With none, the
/// send takes exactly the path it took before extensions existed — no input
/// built, no extra lock, no copy of the prompt, and a send that finds a turn
/// running is `TurnInProgress` again rather than a kept handle (nothing was
/// admitted, so there is nothing to keep).
pub fn admits_prompts() -> bool {
    if !crate::acp::ext_bridge::is_installed() {
        return false;
    }
    crate::acp::ext_bridge::current()
        .hooks
        .handles(codeg_extension::capability::HookEvent::PromptBefore)
}

// ---------------------------------------------------------------------------
// The two stores: one-shot handles, and pulled notes' admissions
// ---------------------------------------------------------------------------
//
// Both are process-wide maps behind `std::sync::Mutex`es that are only ever
// taken in synchronous code — never across an `.await`, never while another
// lock of this module is held. The handles sweep what outlived
// `PROMPT_HANDLE_TTL` whenever they are written; a note's admission lives as
// long as the note (the turn's clear, the connection's end). Each keeps its size in an
// atomic so the paths that run while extensions are off (a turn clearing its
// notes, a connection going away) skip the lock entirely when nothing is kept.

struct KeptHandle {
    retained: RetainedPrompt,
    /// Admit the original again whatever the activations say: a feedback
    /// note exchanged for a resend goes out as an ordinary prompt (plan §7.3
    /// "重发").
    always_readmit: bool,
}

struct KeptNote {
    /// The note's admission: its approved text and frames (the wire payload),
    /// its original, its activations.
    admission: PromptAdmission,
    /// A re-admission refused the note: it is not handed to the agent.
    denied: bool,
}

static HANDLES: LazyLock<Mutex<HashMap<PromptHandle, KeptHandle>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static HANDLE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Keyed by `(connection id, feedback id)`.
static NOTES: LazyLock<Mutex<HashMap<(String, String), KeptNote>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NOTE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Connections torn down ([`forget_connection`]) while a note submission
/// was in progress ([`NoteSubmission`]), so that a note whose submission was
/// still in its chain when its connection went away is not kept after the
/// connection's notes were dropped. Taken only after `NOTES`, by both sides.
/// Only filled while a submission is in progress, and emptied when the last
/// one ends: no note of a gone connection can be kept after that.
static GONE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Note submissions in progress ([`NoteSubmission`]).
static NOTE_SUBMISSIONS: AtomicUsize = AtomicUsize::new(0);

/// A note submission in progress (`submit_feedback_for_turn`), from before
/// it looks its connection up until after its note is kept or not
/// ([`retain_pending_feedback`]): while one is, [`forget_connection`]
/// remembers the connections it drops in `GONE`.
#[derive(Debug)]
pub struct NoteSubmission(());

impl NoteSubmission {
    fn begin() -> Self {
        NOTE_SUBMISSIONS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for NoteSubmission {
    fn drop(&mut self) {
        if NOTE_SUBMISSIONS.fetch_sub(1, Ordering::SeqCst) == 1 {
            // The last one: no later note can be for a connection already
            // gone (a submission begun from now on finds it gone). Under
            // `NOTES`, so a connection dropped meanwhile by a submission
            // begun since stays remembered.
            let _notes = lock(&NOTES);
            if NOTE_SUBMISSIONS.load(Ordering::SeqCst) == 0 {
                lock(&GONE).clear();
            }
        }
    }
}

/// A [`NoteSubmission`] for a note that may be admitted ([`admits_prompts`]);
/// `None` otherwise: then nothing is admitted or kept for the note.
pub fn note_submission() -> Option<NoteSubmission> {
    admits_prompts().then(NoteSubmission::begin)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Plain maps every critical section leaves consistent: a poisoned lock
    // (a panic elsewhere while holding it) is recovered, not propagated.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn expired(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) >= PROMPT_HANDLE_TTL
}

fn keep_handle(retained: RetainedPrompt, always_readmit: bool, now: Instant) -> PromptHandle {
    let handle = retained.handle.clone();
    let mut handles = lock(&HANDLES);
    handles.retain(|_, kept| !expired(kept.retained.retained_at, now));
    handles.insert(
        handle.clone(),
        KeptHandle {
            retained,
            always_readmit,
        },
    );
    HANDLE_COUNT.store(handles.len(), Ordering::Relaxed);
    handle
}

/// Take what `handle` keeps for a send on `conn_id` into `conversation_id`
/// (the connection's bound row, or the row the send names). One-shot: a taken
/// handle is gone. A handle is only good for the destination it was kept for:
/// one bound to a conversation goes into that conversation and no other (a
/// send that names none — a fresh row — is refused too); one with no
/// conversation goes out on the connection that kept it. A refused handle is
/// left in place.
fn take_handle(
    handle: &PromptHandle,
    conn_id: &str,
    conversation_id: Option<i32>,
    now: Instant,
) -> Result<KeptHandle, AdmissionError> {
    let mut handles = lock(&HANDLES);
    handles.retain(|_, kept| !expired(kept.retained.retained_at, now));
    let taken = match handles.get(handle) {
        None => Err(AdmissionError::HandleRejected(format!(
            "{handle} is unknown, already used or expired"
        ))),
        Some(kept) => match (kept.retained.conversation_id, conversation_id) {
            (Some(bound), Some(asked)) if bound != asked => Err(AdmissionError::HandleRejected(
                format!("{handle} belongs to conversation {bound}, not {asked}"),
            )),
            (Some(bound), None) => Err(AdmissionError::HandleRejected(format!(
                "{handle} belongs to conversation {bound}"
            ))),
            (None, _) if kept.retained.conn_id != conn_id => {
                Err(AdmissionError::HandleRejected(format!(
                    "{handle} belongs to another connection"
                )))
            }
            _ => handles
                .remove(handle)
                .ok_or_else(|| AdmissionError::HandleRejected(format!("{handle} is unknown"))),
        },
    };
    HANDLE_COUNT.store(handles.len(), Ordering::Relaxed);
    taken
}

/// A handle taken for one send, until the send settles: dropped without
/// [`HandleReservation::consume`] — the send failed before it went out, or
/// its caller went away mid-way (an HTTP client disconnecting) — it puts the
/// handle back as it was, so the queued row stays sendable. Consumed once the
/// prompt is enqueued, refused by an extension, or kept under a fresh handle.
pub struct HandleReservation {
    kept: Option<KeptHandle>,
}

impl HandleReservation {
    /// The send went out, was refused, or was kept under another handle:
    /// nothing is put back.
    pub fn consume(&mut self) {
        self.kept = None;
    }

    /// The conversation the handle is bound to, if any.
    pub fn conversation_id(&self) -> Option<i32> {
        self.kept
            .as_ref()
            .and_then(|kept| kept.retained.conversation_id)
    }

    /// The draft the handle kept, as the person wrote it; `None` once
    /// consumed.
    pub fn original(&self) -> Option<&[PromptInputBlock]> {
        self.kept
            .as_ref()
            .map(|kept| kept.retained.original.as_slice())
    }
}

impl Drop for HandleReservation {
    fn drop(&mut self) {
        if let Some(kept) = self.kept.take() {
            keep_handle(kept.retained, kept.always_readmit, Instant::now());
        }
    }
}

impl std::fmt::Debug for HandleReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandleReservation")
            .field("held", &self.kept.is_some())
            .finish()
    }
}

/// An admission made before the send's own entry point: a send by handle,
/// resolved — with the handle it came from, given back if the send does not
/// go out — or a delegated task admitted before its folder row is made (no
/// handle).
#[derive(Debug)]
pub struct PreparedSend {
    pub admission: PromptAdmission,
    pub reservation: Option<HandleReservation>,
}

fn retain_prompt(
    admission: PromptAdmission,
    conn_id: &str,
    conversation_id: Option<i32>,
    always_readmit: bool,
) -> PromptHandle {
    let now = Instant::now();
    let retained = RetainedPrompt {
        handle: PromptHandle::generate(),
        conn_id: conn_id.to_string(),
        conversation_id: conversation_id.or(admission.context.conversation_id),
        // Whatever it was admitted as, a handle goes out as a prompt.
        kind: PromptKind::Prompt,
        source: admission.source.clone(),
        original: admission.original.clone(),
        admission,
        retained_at: now,
    };
    keep_handle(retained, always_readmit, now)
}

/// Put back what a send by handle took and then could not send (the
/// connection went away, the row could not be linked, …): the queued row
/// stays sendable under the same handle. A send that was refused by an
/// extension, or that was rerouted under a fresh handle, does not come here.
pub fn restore_prompt_handle(
    handle: PromptHandle,
    conn_id: &str,
    conversation_id: Option<i32>,
    admission: PromptAdmission,
) {
    let now = Instant::now();
    let retained = RetainedPrompt {
        handle,
        conn_id: conn_id.to_string(),
        conversation_id: conversation_id.or(admission.context.conversation_id),
        kind: PromptKind::Prompt,
        source: admission.source.clone(),
        original: admission.original.clone(),
        admission,
        retained_at: now,
    };
    keep_handle(retained, false, now);
}

/// Drop what the pull-channel notes `ids` of `conn_id` keep: the turn they
/// belonged to is over (the next prompt's `UserMessage` cleared them,
/// `SessionState::apply_event`). Synchronous and cheap; takes no lock when
/// nothing is kept, so it is safe under the session state's write lock. A
/// note already exchanged for a prompt handle keeps its original there.
pub fn forget_pending_feedback<'a>(conn_id: &str, ids: impl IntoIterator<Item = &'a str>) {
    if NOTE_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut notes = lock(&NOTES);
    for id in ids {
        notes.remove(&(conn_id.to_string(), id.to_string()));
    }
    NOTE_COUNT.store(notes.len(), Ordering::Relaxed);
}

/// Drop what `conn_id` keeps that nothing else can use once it is gone: its
/// pulled notes' admissions, and the handles admitted on it with no
/// conversation to be sent into. Handles bound to a conversation stay — a
/// reconnect sends them on its new connection (re-admitted there) — until
/// they are used, released or expire. Takes no lock when nothing is kept.
pub fn forget_connection(conn_id: &str) {
    if NOTE_SUBMISSIONS.load(Ordering::SeqCst) != 0 || NOTE_COUNT.load(Ordering::Relaxed) != 0 {
        let mut notes = lock(&NOTES);
        // Under `NOTES`, so a note kept concurrently is either dropped below
        // or refused by `retain_pending_feedback`. Only while a submission
        // that could still keep one is in progress.
        if NOTE_SUBMISSIONS.load(Ordering::SeqCst) != 0 {
            lock(&GONE).insert(conn_id.to_string());
        }
        notes.retain(|(conn, _), _| conn != conn_id);
        NOTE_COUNT.store(notes.len(), Ordering::Relaxed);
    }
    if HANDLE_COUNT.load(Ordering::Relaxed) != 0 {
        let mut handles = lock(&HANDLES);
        handles.retain(|_, kept| {
            kept.retained.conn_id != conn_id || kept.retained.conversation_id.is_some()
        });
        HANDLE_COUNT.store(handles.len(), Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Seams in the manager
// ---------------------------------------------------------------------------

/// Run `prompt.before` for one send and apply the merged result (plan §7.3
/// "准入阶段" 1–2). Call only when [`enabled`], and only before the send
/// changes any state: no prompt lock held, no rewind done, no row linked or
/// created, nothing broadcast. May take the chain budget (10 s); dropping the
/// future abandons it with nothing changed.
///
/// A source no hook sees ([`PromptSource::internal`]) and an empty draft come
/// back [`PromptAdmission::unchanged`]. The admitted visible blocks are never
/// empty: a chain that would leave nothing to send is answered as a denial,
/// since the caller has already passed its empty-prompt check. Releases the
/// handles the source supersedes. Never fails for a hook's sake — a failing
/// extension is folded in per its `onError`; an `Err` is the connection being
/// gone.
pub async fn admit_prompt(
    manager: &ConnectionManager,
    request: PromptAdmissionRequest<'_>,
) -> Result<AdmissionDecision, AdmissionError> {
    if !request.source.is_admitted()
        || request.blocks.is_empty()
        || !crate::acp::ext_bridge::is_installed()
    {
        release_prompt_handles(request.source.supersedes());
        return Ok(AdmissionDecision::Admit(PromptAdmission::unchanged(
            request.blocks,
        )));
    }
    let context = admission_context(
        manager,
        request.conn_id,
        request.folder_id,
        request.conversation_id,
    )
    .await?;
    let hooks = crate::acp::ext_bridge::current().hooks.clone();
    let decision = admit_until_stopped(
        manager,
        request.conn_id,
        hooks.as_ref(),
        request.kind,
        request.source,
        request.blocks,
        &context,
    )
    .await;
    // Whether it went through or not, this send stands in for them.
    release_prompt_handles(request.source.supersedes());
    Ok(decision)
}

/// [`admit_prompt`] for a message that takes its conversation to `agent`,
/// which has no connection yet: the extensions are asked about the draft as it
/// was written, for that agent, before anything changes for it.
pub(crate) async fn admit_for_agent(
    agent: AgentType,
    conversation_id: i32,
    folder_id: i32,
    source: &PromptSource,
    blocks: &[PromptInputBlock],
) -> AdmissionDecision {
    let asked = source.is_admitted()
        && !blocks.is_empty()
        && crate::acp::ext_bridge::is_installed();
    let decision = if asked {
        let context = AdmissionContext {
            agent: agent.as_wire().into_owned(),
            conversation_id: Some(conversation_id),
            folder_id: Some(folder_id),
            // Nobody has stopped a connection that is only opened for it.
            stops: Some(0),
        };
        let hooks = crate::acp::ext_bridge::current().hooks.clone();
        admit_with(hooks.as_ref(), PromptKind::Prompt, source, blocks, &context).await
    } else {
        AdmissionDecision::Admit(PromptAdmission::unchanged(blocks))
    };
    release_prompt_handles(source.supersedes());
    decision
}

/// [`admit_with`] for a send on `conn_id`, given up as soon as the connection
/// is stopped (plan §7.1, §7.3: stopped while admitted, nothing goes out):
/// a stop during a slow hook chain answers [`stopped_denial`] at once rather
/// than after the chain. Dropping the chain drops its pending hook calls,
/// which cancels them (`$/cancelRequest` to a process that was sent one). A
/// stop that lands as the chain finishes is caught by the check after it.
async fn admit_until_stopped(
    manager: &ConnectionManager,
    conn_id: &str,
    hooks: &dyn ExtensionHooks,
    kind: PromptKind,
    source: &PromptSource,
    draft: &[PromptInputBlock],
    context: &AdmissionContext,
) -> AdmissionDecision {
    tokio::select! {
        biased;
        () = stopped(manager, conn_id, context.stops) => {
            AdmissionDecision::Deny(stopped_denial())
        }
        decision = admit_with(hooks, kind, source, draft, context) => {
            if stopped_since(manager, conn_id, context.stops).await {
                AdmissionDecision::Deny(stopped_denial())
            } else {
                decision
            }
        }
    }
}

/// Resolves once `conn_id` is stopped after its stop count read `stops`
/// ([`stopped_since`]); never when `stops` is `None` or the connection is
/// gone (the send then fails on its own).
async fn stopped(manager: &ConnectionManager, conn_id: &str, stops: Option<u64>) {
    let Some(stops) = stops else {
        return std::future::pending().await;
    };
    let Some(state) = manager.get_state(conn_id).await else {
        return std::future::pending().await;
    };
    let signal = std::sync::Arc::clone(&state.read().await.admission_stopped);
    loop {
        // Registered before the count is read: a stop between the read and
        // the wait still wakes it.
        let notified = signal.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if state.read().await.admission_cancels != stops {
            return;
        }
        notified.await;
    }
}

/// Whether `conn_id` was stopped (`ConnectionManager::cancel`, `stop_work`)
/// since its stop count read `stops`: a send stopped while the extensions
/// admitted it is void (plan §7.1, §7.3) — the person asked for nothing to
/// go out. A connection that is gone is not: the send fails on its own.
async fn stopped_since(manager: &ConnectionManager, conn_id: &str, stops: Option<u64>) -> bool {
    let Some(stops) = stops else {
        return false;
    };
    let Some(state) = manager.get_state(conn_id).await else {
        return false;
    };
    let now = state.read().await.admission_cancels;
    now != stops
}

/// Whether the connection whose session is `state` was stopped since
/// `admission`'s send attempt began (plan §7.1, §7.3): then the send is
/// void and nothing of it may go out. Read under the caller's session guard
/// — at the send gate, in the same critical section as the enqueue — so a
/// stop lands either before (the send is void) or after the prompt was
/// handed to the connection (the stop then ends its turn).
pub fn stopped_since_admitted(
    admission: &PromptAdmission,
    state: &crate::acp::session_state::SessionState,
) -> bool {
    admission
        .context
        .stops
        .is_some_and(|stops| stops != state.admission_cancels)
}

/// What a send stopped while it was admitted comes to: nothing sent, the
/// draft back with the sender ([`PromptDenial::cancelled`]).
pub fn stopped_denial() -> PromptDenial {
    PromptDenial {
        reason: "Stopped before it was sent".to_string(),
        extension: None,
        original: None,
        cancelled: true,
    }
}

/// What `conn_id`'s `prompt.before` input names: its agent, and its bound row
/// and folder (or, before the first link, the ones the caller names). Also
/// the connection's stop count as the send attempt begins
/// ([`stopped_since`]).
async fn admission_context(
    manager: &ConnectionManager,
    conn_id: &str,
    folder_id: Option<i32>,
    conversation_id: Option<i32>,
) -> Result<AdmissionContext, AdmissionError> {
    let state = manager
        .get_state(conn_id)
        .await
        .ok_or_else(|| AdmissionError::Acp(AcpError::ConnectionNotFound(conn_id.to_string())))?;
    let s = state.read().await;
    let context = AdmissionContext {
        agent: s.agent_type.as_wire().into_owned(),
        conversation_id: s.conversation_id.or(conversation_id),
        folder_id: s.folder_id.or(folder_id),
        stops: Some(s.admission_cancels),
    };
    drop(s);
    Ok(context)
}

/// The chain for one draft, applied: the part of admission that needs no
/// manager (unit tests drive it with a fake chain).
async fn admit_with(
    hooks: &dyn ExtensionHooks,
    kind: PromptKind,
    source: &PromptSource,
    draft: &[PromptInputBlock],
    context: &AdmissionContext,
) -> AdmissionDecision {
    let Some(origin) = source.origin().cloned() else {
        return AdmissionDecision::Admit(PromptAdmission::unchanged(draft));
    };
    // Deltas D6: what the hooks see, and everything built from it, carries
    // no route separator — a steer's and a note's text included.
    let mut original = draft.to_vec();
    strip_route_separator_from_prompt(&mut original);
    let input = PromptBeforeInput {
        conversation_id: context.conversation_id.map(|id| id.to_string()),
        folder_id: context.folder_id.map(|id| id.to_string()),
        agent: context.agent.clone(),
        kind,
        origin,
        text: joined_text(&original),
        attachments: attachments_of(&original)
            .into_iter()
            .map(|(_, attachment)| attachment)
            .collect(),
    };
    let result = hooks.prompt_before(input).await;
    apply_result(result, original, kind, source.kept(), context.clone())
}

/// The prompt's text blocks, in order, joined with a blank line: the hook
/// input's `text`, the display copy's text, what a rewrite's hash covers.
fn joined_text(blocks: &[PromptInputBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            PromptInputBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The prompt's attachments as the hook sees them — every block that is not
/// text, in order, numbered from 1 — each with its index in `blocks`.
fn attachments_of(blocks: &[PromptInputBlock]) -> Vec<(usize, PromptAttachment)> {
    fn file_name(uri: &str) -> Option<String> {
        uri.rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    }
    fn known(value: &str) -> Option<String> {
        (!value.is_empty()).then(|| value.to_string())
    }
    let mut attachments = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let (kind, name, mime_type, uri) = match block {
            PromptInputBlock::Text { .. } => continue,
            PromptInputBlock::Image { mime_type, uri, .. } => (
                PromptAttachmentKind::Image,
                None,
                known(mime_type),
                uri.clone(),
            ),
            PromptInputBlock::Resource { uri, mime_type, .. } => (
                PromptAttachmentKind::Resource,
                file_name(uri),
                mime_type.clone(),
                Some(uri.clone()),
            ),
            PromptInputBlock::ResourceLink {
                uri,
                name,
                mime_type,
                ..
            } => (
                PromptAttachmentKind::ResourceLink,
                known(name),
                mime_type.clone(),
                Some(uri.clone()),
            ),
        };
        attachments.push((
            index,
            PromptAttachment {
                id: (attachments.len() + 1).to_string(),
                kind,
                name,
                mime_type,
                uri,
            },
        ));
    }
    attachments
}

fn has_content(blocks: &[PromptInputBlock]) -> bool {
    blocks.iter().any(|block| match block {
        PromptInputBlock::Text { text } => !text.trim().is_empty(),
        _ => true,
    })
}

fn scrubbed(text: &str) -> String {
    text.chars()
        .filter(|c| *c != ROUTE_FRAME_SEPARATOR)
        .collect()
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn clipped(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A fresh send id: `sr-` and a uuid — letters, digits and `-`, 39 characters.
fn new_send_id() -> String {
    format!("sr-{}", uuid::Uuid::new_v4())
}

/// The extensions that changed what the person sees, in chain order: from the
/// trace when it says so, else whoever appended visibly, else every
/// participant.
fn rewriting_instances(
    trace: &[HookTraceEntry],
    visible_appends: &[ExtensionText],
    deps: &HookDeps,
) -> Vec<InstanceId> {
    fn add(instances: &mut Vec<InstanceId>, instance: &InstanceId) {
        if !instances.contains(instance) {
            instances.push(instance.clone());
        }
    }
    let mut instances: Vec<InstanceId> = Vec::new();
    for entry in trace {
        if matches!(
            entry.action,
            HookAction::Rewrote
                | HookAction::Appended { visible: true }
                | HookAction::RemovedAttachments { .. }
        ) {
            add(&mut instances, &entry.instance);
        }
    }
    if instances.is_empty() {
        for append in visible_appends {
            add(&mut instances, &append.instance);
        }
    }
    if instances.is_empty() {
        for activation in deps.iter() {
            add(&mut instances, &activation.instance);
        }
    }
    instances
}

/// Apply the chain's merged result to the (scrubbed) draft — the rules of
/// `codeg_extension::hooks::prompt`'s module documentation.
fn apply_result(
    result: PromptHookResult,
    original: Vec<PromptInputBlock>,
    kind: PromptKind,
    source: PromptSource,
    context: AdmissionContext,
) -> AdmissionDecision {
    let PromptHookResult {
        replace_text,
        removed_attachments,
        visible_appends,
        hidden_appends,
        deny,
        deps,
        trace,
    } = result;
    if let Some(denial) = deny {
        tracing::info!(
            target: "codeg_lib::extensions::hooks",
            extension = %denial.instance,
            kind = ?kind,
            "[extensions] prompt.before refused a send"
        );
        let reason = if denial.reason.trim().is_empty() {
            format!("refused by the extension {}", denial.instance)
        } else {
            denial.reason
        };
        return AdmissionDecision::Deny(PromptDenial {
            reason,
            extension: Some(denial.instance),
            original: None,
            cancelled: false,
        });
    }

    // Visible: the replacement at the first text block's place (first when
    // there was none), the other text blocks gone; attachments kept in order
    // unless removed — never added; visible appends after, in chain order.
    // Extension-produced text is scrubbed of the separator again (plan §7.3).
    let removed: HashSet<usize> = attachments_of(&original)
        .into_iter()
        .filter(|(_, attachment)| removed_attachments.contains(&attachment.id))
        .map(|(index, _)| index)
        .collect();
    let replacement = replace_text.map(|text| scrubbed(&text));
    let mut visible = Vec::with_capacity(original.len() + visible_appends.len());
    let mut replaced = false;
    if let Some(text) = replacement.as_ref() {
        if !original
            .iter()
            .any(|block| matches!(block, PromptInputBlock::Text { .. }))
        {
            if !text.trim().is_empty() {
                visible.push(PromptInputBlock::Text { text: text.clone() });
            }
            replaced = true;
        }
    }
    for (index, block) in original.iter().enumerate() {
        match block {
            PromptInputBlock::Text { .. } => match replacement.as_ref() {
                None => visible.push(block.clone()),
                Some(text) if !replaced => {
                    replaced = true;
                    if !text.trim().is_empty() {
                        visible.push(PromptInputBlock::Text { text: text.clone() });
                    }
                }
                Some(_) => {}
            },
            _ => {
                if !removed.contains(&index) {
                    visible.push(block.clone());
                }
            }
        }
    }
    for append in &visible_appends {
        let text = scrubbed(&append.text);
        if !text.trim().is_empty() {
            visible.push(PromptInputBlock::Text { text });
        }
    }
    strip_route_separator_from_prompt(&mut visible);
    if !has_content(&visible) {
        let extension = rewriting_instances(&trace, &visible_appends, &deps)
            .into_iter()
            .next();
        return AdmissionDecision::Deny(PromptDenial {
            reason: "an extension left nothing to send".to_string(),
            extension,
            original: None,
            cancelled: false,
        });
    }

    // Hidden: each extension's texts, joined, in one `extension-context v1`
    // frame of at most 32 KB, in chain order.
    let mut hidden: Vec<(InstanceId, String)> = Vec::new();
    for append in &hidden_appends {
        let text = scrubbed(&append.text);
        if text.trim().is_empty() {
            continue;
        }
        match hidden
            .iter_mut()
            .find(|(instance, _)| *instance == append.instance)
        {
            Some((_, body)) => {
                body.push_str("\n\n");
                body.push_str(&text);
            }
            None => hidden.push((append.instance.clone(), text)),
        }
    }
    let mut extension_frames = Vec::new();
    for (instance, body) in hidden {
        let body = clipped(body, MAX_EXTENSION_CONTEXT_BYTES);
        match agent_mentions::render_extension_context_frame(&instance.to_string(), &body) {
            Some(frame) => extension_frames.push(PromptInputBlock::Text { text: frame }),
            None => tracing::warn!(
                target: "codeg_lib::extensions::hooks",
                extension = %instance,
                "[extensions] hidden prompt context could not be framed; dropped"
            ),
        }
    }

    // A rewrite of what the person sees: a send id, in a `send-ref v1` frame
    // after the context frames (deltas D12), and the record of it.
    let rewrite = if visible != original {
        let send_id = new_send_id();
        if let Some(frame) = agent_mentions::render_send_ref_frame(&send_id) {
            extension_frames.push(PromptInputBlock::Text { text: frame });
        }
        Some(PromptRewrite {
            send_id,
            extensions: rewriting_instances(&trace, &visible_appends, &deps),
            rewritten_text_sha256: sha256_hex(&joined_text(&visible)),
            original_text: joined_text(&original),
        })
    } else {
        None
    };
    if !trace.is_empty() {
        tracing::debug!(
            target: "codeg_lib::extensions::hooks",
            kind = ?kind,
            steps = trace.len(),
            rewritten = rewrite.is_some(),
            frames = extension_frames.len(),
            "[extensions] prompt.before admitted a send"
        );
    }
    let display = PromptDisplayCopy::of_blocks(&visible);
    AdmissionDecision::Admit(PromptAdmission {
        visible,
        extension_frames,
        display,
        rewrite,
        deps,
        trace,
        original,
        source,
        kind,
        context,
    })
}

/// A prompt that was admitted and then found a turn running — the prompt
/// lock's early check, or the send gate in `send_prompt_inner` — kept under a
/// fresh one-shot handle for the composer to queue (plan §7.3 "转道").
/// `None` when there is nothing to keep (no admission ran) and for a prompt an
/// extension sent through the host API, which nobody queues: the caller then
/// fails with `TurnInProgress`, as it always did. Synchronous: safe under the
/// prompt lock.
pub fn reroute_prompt(
    admission: Option<PromptAdmission>,
    conn_id: &str,
    conversation_id: Option<i32>,
) -> Option<PromptReroute> {
    let admission = admission?;
    if !admission.source.is_admitted() || admission.source.is_extension() {
        return None;
    }
    let display = admission.display.clone();
    let handle = retain_prompt(admission, conn_id, conversation_id, false);
    Some(PromptReroute {
        handle: Some(handle),
        display,
    })
}

/// A steer or note that was not taken — every way `submit_feedback` used to
/// answer `NoActiveTurn` — as what the caller sends instead. Without an
/// admission (extensions off) there is no handle and `display` is the note
/// as written; with one, the admission is kept under a fresh handle and the
/// display copy is the approved one. Synchronous.
pub fn reroute_feedback(
    admission: Option<PromptAdmission>,
    conn_id: &str,
    display: PromptDisplayCopy,
) -> PromptReroute {
    let Some(admission) = admission else {
        return PromptReroute {
            handle: None,
            display,
        };
    };
    if !admission.source.is_admitted() || admission.source.is_extension() {
        return PromptReroute {
            handle: None,
            display,
        };
    }
    let display = admission.display.clone();
    let handle = retain_prompt(admission, conn_id, None, false);
    PromptReroute {
        handle: Some(handle),
        display,
    }
}

/// Keep a pull-channel note's admission beside the queued note (plan §7.3
/// "MCP 拉取式反馈"): the note itself carries the display copy; the wire
/// payload (approved text plus its extension context frame), the original and
/// the activations stay here, keyed by the note's id, until the agent reads it
/// or the turn's notes are cleared. Synchronous: called right after the gated
/// emit that queued the note.
///
/// Kept for as long as the note is (no expiry): the next turn's clear
/// ([`forget_pending_feedback`]) or the connection going away
/// ([`forget_connection`]) drops it, so a note waiting unread for a resend
/// always still has its original.
pub fn retain_pending_feedback(conn_id: &str, feedback_id: &str, admission: PromptAdmission) {
    let mut notes = lock(&NOTES);
    if lock(&GONE).contains(conn_id) {
        return;
    }
    notes.insert(
        (conn_id.to_string(), feedback_id.to_string()),
        KeptNote {
            admission,
            denied: false,
        },
    );
    NOTE_COUNT.store(notes.len(), Ordering::Relaxed);
}

/// What a send by `handle` stands for (`acp_prompt` with `promptHandle`,
/// `ConnectionManager::send_prompt_by_handle`): the kept admission when it was
/// for this connection's agent and every activation it depends on is still
/// current, else the kept original admitted again — as a prompt, whatever it
/// was first admitted as. Takes the handle
/// under a [`HandleReservation`]: a second use is rejected, and the handle is
/// put back if this future or the send after it is dropped before the prompt
/// is enqueued. A handle bound to another destination (see `take_handle`),
/// unknown, used or expired is [`AdmissionError::HandleRejected`]. Runs where
/// [`admit_prompt`] does. A refusal comes back with its reservation for the
/// caller to consume.
pub async fn resolve_prompt_handle(
    manager: &ConnectionManager,
    conn_id: &str,
    conversation_id: Option<i32>,
    handle: &PromptHandle,
) -> Result<(AdmissionDecision, HandleReservation), AdmissionError> {
    let (bound, stops, agent) = match manager.get_state(conn_id).await {
        Some(state) => {
            let s = state.read().await;
            let agent = s.agent_type.as_wire().into_owned();
            (s.conversation_id, s.admission_cancels, agent)
        }
        None => {
            return Err(AdmissionError::Acp(AcpError::ConnectionNotFound(
                conn_id.to_string(),
            )))
        }
    };
    let kept = take_handle(handle, conn_id, bound.or(conversation_id), Instant::now())?;
    // One that waited to go to another agent was admitted for that one.
    let asked_for = &kept.retained.admission.context.agent;
    let reuse = !kept.always_readmit
        && kept.retained.conn_id == conn_id
        && (asked_for.is_empty() || *asked_for == agent)
        && still_current(&kept.retained.admission);
    let reused = reuse.then(|| kept.retained.admission.clone());
    let retained = kept.retained.clone();
    let reservation = HandleReservation { kept: Some(kept) };
    let decision = match reused {
        Some(mut admission) => {
            // Sent as a prompt now: a re-admission under the prompt lock asks
            // the chain about a prompt, not the steer or note it once was.
            admission.kind = PromptKind::Prompt;
            // This send is an attempt of its own: a stop before it (say, the
            // one that ended the turn the prompt was held for) does not void
            // it.
            admission.context.stops = Some(stops);
            AdmissionDecision::Admit(admission)
        }
        // A failure drops the reservation, which puts the handle back.
        None => match readmit_on(manager, conn_id, &retained).await? {
            // The queue row only had the display copy: the refusal hands the
            // person's own draft back (CCR X3-3).
            AdmissionDecision::Deny(mut denial) => {
                denial.original = Some(denied_original(&retained.original).await);
                AdmissionDecision::Deny(denial)
            }
            admitted => admitted,
        },
    };
    Ok((decision, reservation))
}

/// Take `handle` for a send into `conversation_id` that has its draft admitted
/// anew: the draft as the person wrote it, and who sent it. The reservation as
/// in [`resolve_prompt_handle`].
pub(crate) fn reserve_prompt_handle(
    handle: &PromptHandle,
    conn_id: &str,
    conversation_id: i32,
) -> Result<(Vec<PromptInputBlock>, PromptSource, HandleReservation), AdmissionError> {
    let kept = take_handle(handle, conn_id, Some(conversation_id), Instant::now())?;
    let (original, source) = (kept.retained.original.clone(), kept.retained.source.clone());
    Ok((original, source, HandleReservation { kept: Some(kept) }))
}

/// What a send by handle that a re-admission refused gives back to the
/// composer ([`PromptDenial::original`], CCR X3-3): the draft the handle kept
/// — not the approved display copy its queue row showed — projected the way a
/// live `UserMessage` is. Uploaded images (web mode sends them as `file://`
/// markers, see `prompt_hydration`) are read back in so they carry their
/// bytes, under the same checks and the same per-prompt total as a send; when
/// the draft as a whole cannot be, each image is read on its own, so one that
/// can no longer be read costs only itself — it is left out rather than
/// handed back empty. The text always comes back. Nothing is sent and nothing
/// changes.
pub async fn denied_original(original: &[PromptInputBlock]) -> PromptDisplayCopy {
    use crate::acp::prompt_hydration::{
        file_uri_to_path, hydrate_prompt_blocks, HYDRATION_TOTAL_MAX_BYTES,
    };

    /// The upload a block stands in for, when it is an image marker
    /// (`prompt_hydration`'s two shapes).
    fn marker_uri(block: &PromptInputBlock) -> Option<&str> {
        match block {
            PromptInputBlock::Image {
                data,
                uri: Some(uri),
                ..
            } if data.is_empty() => Some(uri),
            PromptInputBlock::Resource {
                uri,
                mime_type: Some(mime),
                blob: Some(blob),
                ..
            } if blob.is_empty() && mime.starts_with("image/") => Some(uri),
            _ => None,
        }
    }

    /// The raw bytes a hydrated image block carries (its base64, decoded
    /// length).
    fn payload_bytes(block: &PromptInputBlock) -> u64 {
        let encoded = match block {
            PromptInputBlock::Image { data, .. } => data.as_str(),
            PromptInputBlock::Resource {
                blob: Some(blob), ..
            } => blob.as_str(),
            _ => return 0,
        };
        let padding = encoded.bytes().rev().take_while(|b| *b == b'=').count();
        ((encoded.len() / 4 * 3).saturating_sub(padding)) as u64
    }

    let root = crate::paths::codeg_uploads_root();
    let mut blocks = original.to_vec();
    if let Err(e) = hydrate_prompt_blocks(&mut blocks, &root).await {
        tracing::debug!(
            target: "codeg_lib::extensions::hooks",
            error = %e,
            "[extensions] a refused prompt's images are read back one by one"
        );
        blocks = original.to_vec();
        // Raw bytes taken so far, checked against the per-prompt total
        // before each read.
        let mut total: u64 = 0;
        for block in blocks.iter_mut() {
            let Some(path) = marker_uri(block).and_then(file_uri_to_path) else {
                continue;
            };
            let Ok(meta) = tokio::fs::metadata(&path).await else {
                continue;
            };
            if total.saturating_add(meta.len()) > HYDRATION_TOTAL_MAX_BYTES {
                continue;
            }
            let mut one = [block.clone()];
            if hydrate_prompt_blocks(&mut one, &root).await.is_err() {
                continue;
            }
            let [filled] = one;
            // Charged what was actually read (the file may have changed since
            // it was looked at); one that no longer fits is left out.
            let read = payload_bytes(&filled);
            if total.saturating_add(read) > HYDRATION_TOTAL_MAX_BYTES {
                continue;
            }
            total = total.saturating_add(read);
            *block = filled;
        }
    }
    let mut copy = PromptDisplayCopy::of_blocks(&blocks);
    copy.blocks
        .retain(|block| !matches!(block, UserMessageBlock::Image { data, .. } if data.is_empty()));
    copy
}

/// Exchange an unread feedback note for a one-shot prompt handle (plan §7.3
/// "重发"): the note's original is kept under the new handle — out of reach
/// of the next turn clearing the notes — until the handle is sent or
/// released, and the send admits it again as an ordinary prompt. While
/// extensions are off the answer carries no handle and the note's display
/// copy, which the composer resends as it always did.
pub async fn exchange_feedback_handle(
    manager: &ConnectionManager,
    conn_id: &str,
    feedback_id: &str,
) -> Result<PromptReroute, AdmissionError> {
    let state = manager
        .get_state(conn_id)
        .await
        .ok_or_else(|| AdmissionError::Acp(AcpError::ConnectionNotFound(conn_id.to_string())))?;
    let s = state.read().await;
    let note = s
        .feedback
        .iter()
        .find(|note| note.id == feedback_id)
        .cloned();
    let context = AdmissionContext {
        agent: s.agent_type.as_wire().into_owned(),
        conversation_id: s.conversation_id,
        folder_id: s.folder_id,
        stops: Some(s.admission_cancels),
    };
    // The person's own note: its kept original when it was admitted. Read
    // under the same session guard as the note itself — the next turn's clear
    // drops both under the session's write guard — so the note and its
    // original are seen together or not at all. Synchronous, no await.
    let kept = if note.is_some() && NOTE_COUNT.load(Ordering::Relaxed) != 0 {
        let notes = lock(&NOTES);
        notes
            .get(&(conn_id.to_string(), feedback_id.to_string()))
            .map(|kept| {
                (
                    kept.admission.original.clone(),
                    kept.admission.source.clone(),
                )
            })
    } else {
        None
    };
    drop(s);
    let Some(note) = note else {
        return Err(AdmissionError::HandleRejected(format!(
            "feedback {feedback_id} is no longer there to resend"
        )));
    };
    // Only an unread note was kept as an admitted original. A native prompt
    // the agent rejected was not: the frontend resends its draft as a fresh
    // prompt instead of trading it here.
    if note.status != FeedbackStatus::Pending {
        return Err(AdmissionError::HandleRejected(format!(
            "feedback {feedback_id} was already read by the agent"
        )));
    }
    let display = PromptDisplayCopy {
        text: note.text.clone(),
        blocks: note.blocks.clone().unwrap_or_else(|| {
            vec![UserMessageBlock::Text {
                text: note.text.clone(),
            }]
        }),
    };
    if !enabled() {
        return Ok(PromptReroute {
            handle: None,
            display,
        });
    }
    // Its text when nothing was kept (queued while extensions were off).
    let (original, source) = kept.unwrap_or_else(|| {
        (
            vec![PromptInputBlock::Text {
                text: note.text.clone(),
            }],
            PromptSource::user(),
        )
    });
    let placeholder = PromptAdmission {
        visible: original.clone(),
        extension_frames: Vec::new(),
        display: display.clone(),
        rewrite: None,
        deps: HookDeps::new(),
        trace: Vec::new(),
        original,
        source,
        kind: PromptKind::Prompt,
        context,
    };
    let conversation_id = placeholder.context.conversation_id;
    let handle = retain_prompt(placeholder, conn_id, conversation_id, true);
    Ok(PromptReroute {
        handle: Some(handle),
        display,
    })
}

/// Drop what `handles` keep (a queued row cancelled, a superseding send
/// admitted). Unknown handles are ignored.
pub fn release_prompt_handles(handles: &[PromptHandle]) {
    if handles.is_empty() || HANDLE_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut kept = lock(&HANDLES);
    for handle in handles {
        kept.remove(handle);
    }
    HANDLE_COUNT.store(kept.len(), Ordering::Relaxed);
}

/// Whether every activation `admission` depends on is still current — the
/// re-check after the prompt lock is taken (plan §7.3 "准入阶段" 3). A
/// snapshot: the use itself goes through [`commit_admitted`].
pub fn still_current(admission: &PromptAdmission) -> bool {
    if admission.deps.is_empty() || !crate::acp::ext_bridge::is_installed() {
        return true;
    }
    deps_current(&crate::acp::ext_bridge::current().gate, &admission.deps)
}

fn deps_current(gate: &RevocationGate, deps: &HookDeps) -> bool {
    deps.iter().all(|activation| gate.is_valid(activation))
}

/// Admit `retained`'s original again, as the send it was kept for (a handle
/// whose activations changed, a pulled note whose did).
pub async fn readmit(
    manager: &ConnectionManager,
    retained: &RetainedPrompt,
) -> Result<AdmissionDecision, AdmissionError> {
    readmit_on(manager, &retained.conn_id, retained).await
}

/// [`readmit`] for a send going out on `conn_id` (a handle may be sent on a
/// reconnected connection of the same conversation).
async fn readmit_on(
    manager: &ConnectionManager,
    conn_id: &str,
    retained: &RetainedPrompt,
) -> Result<AdmissionDecision, AdmissionError> {
    readmit_draft(
        manager,
        conn_id,
        retained.kind,
        &retained.source,
        &retained.original,
        &retained.admission.context,
        None,
    )
    .await
}

/// Admit `previous`'s original again on `conn_id`, as what it was admitted as:
/// the prompt lock's re-check found an activation it depended on changed.
pub async fn readmit_admission(
    manager: &ConnectionManager,
    conn_id: &str,
    previous: &PromptAdmission,
) -> Result<AdmissionDecision, AdmissionError> {
    readmit_draft(
        manager,
        conn_id,
        previous.kind,
        &previous.source,
        &previous.original,
        &previous.context,
        previous.context.stops,
    )
    .await
}

/// Admits `original` again on `conn_id` as `kind`, naming what `previous`
/// named. `carried_stops`: the stop count of the send attempt this
/// re-admission belongs to; `None` starts an attempt of its own.
async fn readmit_draft(
    manager: &ConnectionManager,
    conn_id: &str,
    kind: PromptKind,
    source: &PromptSource,
    original: &[PromptInputBlock],
    previous: &AdmissionContext,
    carried_stops: Option<u64>,
) -> Result<AdmissionDecision, AdmissionError> {
    if !source.is_admitted() || original.is_empty() || !crate::acp::ext_bridge::is_installed() {
        return Ok(AdmissionDecision::Admit(PromptAdmission::unchanged(
            original,
        )));
    }
    let mut context = admission_context(
        manager,
        conn_id,
        previous.folder_id,
        previous.conversation_id,
    )
    .await?;
    // Within one send attempt (the prompt lock's re-check), a stop since the
    // attempt began still counts; a send by handle is an attempt of its own.
    if let Some(stops) = carried_stops {
        context.stops = Some(stops);
    }
    let hooks = crate::acp::ext_bridge::current().hooks.clone();
    Ok(admit_until_stopped(
        manager,
        conn_id,
        hooks.as_ref(),
        kind,
        source,
        original,
        &context,
    )
    .await)
}

/// Use an admission's result inside the revocation gate (plan §7.1): check
/// that its activations are current, run `effect`, register the use — one
/// critical section. `effect` is synchronous (the enqueue); a revoked
/// activation runs nothing and fails with [`AdmissionError::Revoked`], and
/// the caller admits again. Without an admission, or with one no extension
/// took part in, it just runs `effect`.
///
/// Lock order: the gate comes first (`codeg_extension::gate`), so the effect
/// takes no lock of its own that some other effect could hold; the caller may
/// hold the session state's write guard and lend it to `effect`.
pub fn commit_admitted<T>(
    admission: Option<&PromptAdmission>,
    effect: impl FnOnce() -> T,
) -> Result<T, AdmissionError> {
    match admission {
        Some(admitted) if !admitted.deps.is_empty() && crate::acp::ext_bridge::is_installed() => {
            commit_in(
                &crate::acp::ext_bridge::current().gate,
                &admitted.deps,
                effect,
            )
        }
        _ => Ok(effect()),
    }
}

fn commit_in<T>(
    gate: &RevocationGate,
    deps: &HookDeps,
    effect: impl FnOnce() -> T,
) -> Result<T, AdmissionError> {
    gate.commit(deps.as_slice(), InFlightKind::HookResult, |_| {
        Ok::<T, ExtError>(effect())
    })
    .map(|committed| committed.into_value())
    .map_err(|error| {
        AdmissionError::Revoked(format!(
            "{}; nothing was sent — send it again",
            ExtError::from(error)
        ))
    })
}

/// Register the use of `admission`'s result as in flight from now on, for a
/// send that has to change state before its enqueue can be committed (an
/// edited message's rewind): checked against the revocation gate once, here,
/// before anything changes — a revoked activation is
/// [`AdmissionError::Revoked`] with nothing done — and then held, so a
/// revocation after this point waits (its drain) for the guard, dropped once
/// the prompt is enqueued or the send gives up. `None` when there is nothing
/// to hold (no admission, or no extension took part); the enqueue then uses
/// [`commit_admitted`] as usual, which with a guard held it must not (the
/// activation may be revoked by then, and the guard already stands for it).
pub fn hold_admitted(
    admission: Option<&PromptAdmission>,
) -> Result<Option<InFlightGuard>, AdmissionError> {
    let Some(admitted) = admission else {
        return Ok(None);
    };
    if admitted.deps.is_empty() || !crate::acp::ext_bridge::is_installed() {
        return Ok(None);
    }
    crate::acp::ext_bridge::current()
        .gate
        .commit(admitted.deps.as_slice(), InFlightKind::HookResult, |_| {
            Ok::<(), ExtError>(())
        })
        .map(|committed| Some(committed.into_parts().1))
        .map_err(|error| {
            AdmissionError::Revoked(format!(
                "{}; nothing was sent — send it again",
                ExtError::from(error)
            ))
        })
}

/// The `prompt_rewritten` event for a send admitted as `admission`, echoed
/// under `message_id` (the same id its `UserMessage` carries); `None` when no
/// extension rewrote what the person sees.
pub fn rewrite_event(message_id: &str, admission: &PromptAdmission) -> Option<AcpEvent> {
    let rewrite = admission.rewrite.as_ref()?;
    Some(AcpEvent::PromptRewritten {
        message_id: message_id.to_string(),
        display: admission.display.clone(),
        send_id: rewrite.send_id.clone(),
        extensions: rewrite.extensions.clone(),
    })
}

/// [`rewrite_event`] for a send whose `UserMessage` echoes `echo` — the
/// approved blocks projected AFTER upload hydration, so an uploaded image
/// carries its bytes: the approved copy that replaces the sender's optimistic
/// one is exactly what every viewer's echo shows.
pub fn rewrite_event_for_echo(
    message_id: &str,
    admission: &PromptAdmission,
    echo: &[UserMessageBlock],
) -> Option<AcpEvent> {
    let rewrite = admission.rewrite.as_ref()?;
    Some(AcpEvent::PromptRewritten {
        message_id: message_id.to_string(),
        display: PromptDisplayCopy {
            text: admission.display.text.clone(),
            blocks: echo.to_vec(),
        },
        send_id: rewrite.send_id.clone(),
        extensions: rewrite.extensions.clone(),
    })
}

/// The `prompt_rewrites` row of a rewritten send that went out on
/// `conversation_id`; `None` when nothing was rewritten. The original draft is
/// kept whole only when it carried attachments, with uploaded images reduced
/// to their markers and embedded blobs dropped (never their bytes).
pub fn rewrite_record(
    conversation_id: i32,
    admission: &PromptAdmission,
) -> Option<PromptRewriteRecord> {
    let rewrite = admission.rewrite.as_ref()?;
    let has_attachments = admission
        .original
        .iter()
        .any(|block| !matches!(block, PromptInputBlock::Text { .. }));
    let original_blocks = has_attachments.then(|| {
        admission
            .original
            .iter()
            .map(|block| match block {
                PromptInputBlock::Image { mime_type, uri, .. } => PromptInputBlock::Image {
                    data: String::new(),
                    mime_type: mime_type.clone(),
                    uri: uri.clone(),
                },
                PromptInputBlock::Resource {
                    uri,
                    mime_type,
                    text,
                    ..
                } => PromptInputBlock::Resource {
                    uri: uri.clone(),
                    mime_type: mime_type.clone(),
                    text: text.clone(),
                    blob: None,
                },
                other => other.clone(),
            })
            .collect()
    });
    Some(PromptRewriteRecord {
        conversation_id,
        send_id: rewrite.send_id.clone(),
        rewritten_text_sha256: rewrite.rewritten_text_sha256.clone(),
        original_text: rewrite.original_text.clone(),
        original_blocks,
        extensions: rewrite.extensions.clone(),
        created_at: chrono::Utc::now(),
    })
}

// ---------------------------------------------------------------------------
// Seam in the delegation listener
// ---------------------------------------------------------------------------

/// The pending notes as the agent is handed them (plan §7.3: the broker checks
/// again before it hands feedback over): each note kept by
/// [`retain_pending_feedback`] gets its wire payload, after its activations
/// are checked — admitted again from the original when they changed. Notes
/// with nothing kept go as they are. Same ids, same order: `_commit_ids` stay
/// the note ids — except a note a re-admission refused, or one whose
/// extensions kept changing, which is left out (it stays pending, unread, and
/// the person can resend it). Call only when [`enabled`]; holds no lock
/// across its awaits.
///
/// The batch's activations are committed through the revocation gate as one
/// in-flight use; the returned guard stands for the hand-over — hold it until
/// the response is written, so a revocation either comes before the commit
/// (the notes are admitted again) or waits for the write to finish.
pub async fn recheck_pending_feedback_held(
    conn_id: &str,
    pending: Vec<PendingFeedback>,
) -> (Vec<PendingFeedback>, Option<InFlightGuard>) {
    if !crate::acp::ext_bridge::is_installed() || NOTE_COUNT.load(Ordering::Relaxed) == 0 {
        return (pending, None);
    }
    let bridge = crate::acp::ext_bridge::current();
    let hooks = bridge.hooks.clone();
    let gate = bridge.gate.clone();
    recheck_and_hold_with(hooks.as_ref(), &gate, conn_id, pending).await
}

/// [`recheck_pending_feedback_held`] without the hand-over guard.
pub async fn recheck_pending_feedback(
    conn_id: &str,
    pending: Vec<PendingFeedback>,
) -> Vec<PendingFeedback> {
    recheck_pending_feedback_held(conn_id, pending).await.0
}

/// The pending notes as the agent is handed them while extensions are off:
/// a note admitted while they were on goes as the person wrote it — what an
/// extension added to it (now switched off with the rest) is not handed
/// over. Synchronous; takes no lock when nothing is kept.
pub fn pending_feedback_originals(
    conn_id: &str,
    mut pending: Vec<PendingFeedback>,
) -> Vec<PendingFeedback> {
    if NOTE_COUNT.load(Ordering::Relaxed) == 0 {
        return pending;
    }
    let notes = lock(&NOTES);
    for note in &mut pending {
        if let Some(kept) = notes.get(&(conn_id.to_string(), note.id.clone())) {
            note.text = joined_text(&kept.admission.original);
        }
    }
    pending
}

#[cfg(test)]
async fn recheck_pending_feedback_with(
    hooks: &dyn ExtensionHooks,
    gate: &RevocationGate,
    conn_id: &str,
    pending: Vec<PendingFeedback>,
) -> Vec<PendingFeedback> {
    recheck_and_hold_with(hooks, gate, conn_id, pending).await.0
}

async fn recheck_and_hold_with(
    hooks: &dyn ExtensionHooks,
    gate: &RevocationGate,
    conn_id: &str,
    pending: Vec<PendingFeedback>,
) -> (Vec<PendingFeedback>, Option<InFlightGuard>) {
    // The notes that had an admission kept when this hand-over began: one of
    // them whose admission is gone by a later round was cleared meanwhile (a
    // new turn, the connection's end) and is not handed over as plain text.
    let mut admitted_ids: HashSet<String> = HashSet::new();
    for _ in 0..=MAX_READMISSIONS {
        let handed = recheck_once(hooks, gate, conn_id, pending.clone(), &mut admitted_ids).await;
        let mut deps: Vec<ActivationRef> = Vec::new();
        for (_, note_deps) in &handed {
            deps.extend(note_deps.iter().cloned());
        }
        // One critical section for the whole batch: every activation the
        // notes' payloads depend on is still current, and the hand-over is
        // registered as in flight. Revoked meanwhile: the next round admits
        // the affected notes again.
        if let Ok(committed) = gate.commit(&deps, InFlightKind::HookResult, |_| {
            Ok::<(), ExtError>(())
        }) {
            let (_, guard) = committed.into_parts();
            let notes = handed.into_iter().map(|(note, _)| note).collect();
            return (notes, Some(guard));
        }
    }
    // The extensions kept changing: hand over only what depends on none of
    // them; the rest stays pending for the agent's next check.
    tracing::debug!(
        target: "codeg_lib::extensions::hooks",
        "[extensions] pulled notes' extensions kept changing; handing over only the untouched ones"
    );
    let handed = recheck_once(hooks, gate, conn_id, pending, &mut admitted_ids).await;
    let notes = handed
        .into_iter()
        .filter(|(_, note_deps)| note_deps.is_empty())
        .map(|(note, _)| note)
        .collect();
    (notes, None)
}

/// One pass over the batch: each kept note's wire payload (admitted again
/// when an activation changed), with the activations it depends on. A note
/// listed in `admitted_ids` (kept in an earlier pass) whose admission is gone
/// is left out; every note found kept is added to it. A note whose payload
/// would not fit a feedback response on its own is left out too, marked like
/// a refused one (pending, unread, for the person to resend as a prompt).
async fn recheck_once(
    hooks: &dyn ExtensionHooks,
    gate: &RevocationGate,
    conn_id: &str,
    pending: Vec<PendingFeedback>,
    admitted_ids: &mut HashSet<String>,
) -> Vec<(PendingFeedback, HookDeps)> {
    let kept: Vec<Option<(PromptAdmission, bool)>> = {
        let notes = lock(&NOTES);
        pending
            .iter()
            .map(|note| {
                notes
                    .get(&(conn_id.to_string(), note.id.clone()))
                    .map(|kept| (kept.admission.clone(), kept.denied))
            })
            .collect()
    };
    let mut handed = Vec::with_capacity(pending.len());
    for (mut note, kept) in pending.into_iter().zip(kept) {
        let Some((admission, denied)) = kept else {
            if !admitted_ids.contains(&note.id) {
                handed.push((note, HookDeps::new()));
            }
            continue;
        };
        admitted_ids.insert(note.id.clone());
        if denied {
            continue;
        }
        if deps_current(gate, &admission.deps) {
            let wire = note_wire_text(&admission);
            if !fits_feedback_response(&wire) {
                set_note_denied(conn_id, &note.id);
                continue;
            }
            note.text = wire;
            handed.push((note, admission.deps));
            continue;
        }
        let decision = admit_with(
            hooks,
            PromptKind::Feedback,
            &admission.source,
            &admission.original,
            &admission.context,
        )
        .await;
        let key = (conn_id.to_string(), note.id.clone());
        match decision {
            AdmissionDecision::Admit(fresh) => {
                let wire = note_wire_text(&fresh);
                if !fits_feedback_response(&wire) {
                    // Withheld for good only on a result that still stands;
                    // one whose activation was revoked meanwhile leaves the
                    // note for the next check to admit again.
                    if deps_current(gate, &fresh.deps) {
                        set_note_denied(conn_id, &note.id);
                    }
                    continue;
                }
                note.text = wire;
                let deps = fresh.deps.clone();
                if let Some(kept) = lock(&NOTES).get_mut(&key) {
                    kept.admission = fresh;
                }
                handed.push((note, deps));
            }
            AdmissionDecision::Deny(denial) => {
                tracing::info!(
                    target: "codeg_lib::extensions::hooks",
                    feedback_id = %note.id,
                    reason = %denial.reason,
                    "[extensions] a pulled note was refused on re-admission; not handed over"
                );
                if let Some(kept) = lock(&NOTES).get_mut(&key) {
                    kept.denied = true;
                }
            }
        }
    }
    handed
}

/// `pending` without the notes an admission withheld (refused on
/// re-admission, grown past one response): they stay pending, unread, for
/// the person to resend, and must not take a batch's room from the notes
/// after them. Synchronous; takes no lock when nothing is kept.
pub fn without_withheld_feedback(
    conn_id: &str,
    mut pending: Vec<PendingFeedback>,
) -> Vec<PendingFeedback> {
    if NOTE_COUNT.load(Ordering::Relaxed) == 0 {
        return pending;
    }
    let notes = lock(&NOTES);
    pending.retain(|note| {
        !notes
            .get(&(conn_id.to_string(), note.id.clone()))
            .is_some_and(|kept| kept.denied)
    });
    pending
}

/// Mark the kept note `feedback_id` of `conn_id` as not to be handed over.
fn set_note_denied(conn_id: &str, feedback_id: &str) {
    tracing::info!(
        target: "codeg_lib::extensions::hooks",
        feedback_id = %feedback_id,
        "[extensions] a pulled note grew past what one feedback response carries; not handed over"
    );
    if let Some(kept) = lock(&NOTES).get_mut(&(conn_id.to_string(), feedback_id.to_string())) {
        kept.denied = true;
    }
}

/// Whether a pulled note's wire text fits one `check_user_feedback` response
/// on its own (the batch bound's worst-case JSON cost of a note, plus the
/// envelope). A person's own note always does (`MAX_FEEDBACK_CHARS`); what
/// extensions add to it may not, and a note that never fits would be handed
/// over first, in an oversized frame, on every check.
fn fits_feedback_response(wire: &str) -> bool {
    wire.len().saturating_mul(6).saturating_add(128 + 64)
        <= crate::acp::feedback::MAX_FEEDBACK_RESPONSE_BYTES
}

/// Whether an admitted pull-channel note can ride the pull channel at all:
/// its wire payload fits one feedback response. One that does not goes as a
/// prompt instead (the caller reroutes it under a handle).
pub fn pulled_note_fits(admission: &PromptAdmission) -> bool {
    fits_feedback_response(&note_wire_text(admission))
}

/// What the agent reads for a pulled note: the approved text, then its
/// extension frames, joined like the text blocks.
fn note_wire_text(admission: &PromptAdmission) -> String {
    admission
        .visible
        .iter()
        .chain(admission.extension_frames.iter())
        .filter_map(|block| match block {
            PromptInputBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ---------------------------------------------------------------------------
// Seams in the connection loop (wire assembly)
// ---------------------------------------------------------------------------

/// The Codeg-authored tail of a prompt at the agent boundary, appended after
/// the route frames: the admission's extension frames, then the caller's
/// `internal_suffix` (an assistant brief, a receipt's operation frame) exactly
/// as it was and last (deltas D12). Without frames it is the suffix itself, so
/// the payload is byte-identical.
pub fn agent_bound_suffix(
    internal_suffix: Vec<PromptInputBlock>,
    mut extension_frames: Vec<PromptInputBlock>,
) -> Vec<PromptInputBlock> {
    if extension_frames.is_empty() {
        return internal_suffix;
    }
    extension_frames.extend(internal_suffix);
    extension_frames
}

/// A steer's `_session/steering` prompt: the steered blocks followed by the
/// admission's extension frames. Borrowed, unchanged, when there are none.
pub fn steer_wire_blocks(
    blocks: &[PromptInputBlock],
    extension_frames: Vec<PromptInputBlock>,
) -> Cow<'_, [PromptInputBlock]> {
    if extension_frames.is_empty() {
        return Cow::Borrowed(blocks);
    }
    let mut wire = blocks.to_vec();
    wire.extend(extension_frames);
    Cow::Owned(wire)
}

// ---------------------------------------------------------------------------
// `prompt_rewrites`
// ---------------------------------------------------------------------------

fn json_error(error: serde_json::Error) -> AdmissionError {
    AdmissionError::Acp(AcpError::protocol(error.to_string()))
}

/// Store a rewritten prompt's original. Written when the rewritten prompt is
/// admitted into a bound conversation, keyed by `(conversation_id, send_id)`.
pub async fn record_prompt_rewrite(
    db: &DatabaseConnection,
    record: &PromptRewriteRecord,
) -> Result<(), AdmissionError> {
    use crate::db::entities::prompt_rewrites;
    let extensions: Vec<String> = record
        .extensions
        .iter()
        .map(|instance| instance.to_string())
        .collect();
    let extensions = serde_json::to_string(&extensions).map_err(json_error)?;
    let original_blocks = match record.original_blocks.as_ref() {
        Some(blocks) => Some(serde_json::to_string(blocks).map_err(json_error)?),
        None => None,
    };
    prompt_rewrites::ActiveModel {
        id: NotSet,
        conversation_id: Set(record.conversation_id),
        send_id: Set(record.send_id.clone()),
        rewritten_text_sha256: Set(record.rewritten_text_sha256.clone()),
        original_text: Set(record.original_text.clone()),
        original_blocks: Set(original_blocks),
        extensions: Set(extensions),
        created_at: Set(record.created_at),
    }
    .insert(db)
    .await?;
    Ok(())
}

fn record_of(row: crate::db::entities::prompt_rewrites::Model) -> PromptRewriteRecord {
    let extensions = serde_json::from_str::<Vec<String>>(&row.extensions)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| id.parse::<InstanceId>().ok())
        .collect();
    let original_blocks = row
        .original_blocks
        .as_deref()
        .and_then(|json| serde_json::from_str::<Vec<PromptInputBlock>>(json).ok());
    PromptRewriteRecord {
        conversation_id: row.conversation_id,
        send_id: row.send_id,
        rewritten_text_sha256: row.rewritten_text_sha256,
        original_text: row.original_text,
        original_blocks,
        extensions,
        created_at: row.created_at,
    }
}

/// Every rewrite kept for `conversation_id`, oldest first — for a history
/// reload, which pairs each with its turn by the send id read off the turn's
/// `send-ref v1` frame (`agent_mentions::send_ref_ids_in`), never by text.
pub async fn load_prompt_rewrites(
    db: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<PromptRewriteRecord>, AdmissionError> {
    use crate::db::entities::prompt_rewrites;
    let rows = prompt_rewrites::Entity::find()
        .filter(prompt_rewrites::Column::ConversationId.eq(conversation_id))
        .order_by_asc(prompt_rewrites::Column::Id)
        .all(db)
        .await?;
    Ok(rows.into_iter().map(record_of).collect())
}

/// The rewrite `send_id` names in `conversation_id` ("view original").
pub async fn load_prompt_rewrite(
    db: &DatabaseConnection,
    conversation_id: i32,
    send_id: &str,
) -> Result<Option<PromptRewriteRecord>, AdmissionError> {
    use crate::db::entities::prompt_rewrites;
    let row = prompt_rewrites::Entity::find()
        .filter(prompt_rewrites::Column::ConversationId.eq(conversation_id))
        .filter(prompt_rewrites::Column::SendId.eq(send_id))
        .one(db)
        .await?;
    Ok(row.map(record_of))
}

/// A reloaded conversation's user turns against its rewrites (plan §7.3): a
/// turn keeps the `send_id` its parser read off its `send-ref v1` frame only
/// when that id has a row here AND the row's hash matches the turn's visible
/// text (its text blocks joined with a blank line, without what a new session
/// was told ahead of them); otherwise the id is cleared and the turn shows no
/// rewrite marker. Never pairs by text alone.
pub fn pair_prompt_rewrites_with(turns: &mut [MessageTurn], records: &[PromptRewriteRecord]) {
    for turn in turns.iter_mut() {
        let Some(send_id) = turn.send_id.as_deref() else {
            continue;
        };
        let paired = matches!(turn.role, TurnRole::User)
            && records
                .iter()
                .any(|record| record.send_id == send_id && rewrite_matches_turn(record, turn));
        if !paired {
            turn.send_id = None;
        }
    }
}

/// [`pair_prompt_rewrites_with`] against `conversation_id`'s stored rewrites,
/// for the detail a history load hands out. Reads nothing when no turn carries
/// a send id; when the rows cannot be read, every send id is cleared (no
/// marker beats a wrong one).
#[codeg_macros::boxed_async]
pub async fn pair_prompt_rewrites(
    db: &DatabaseConnection,
    conversation_id: i32,
    turns: &mut [MessageTurn],
) {
    if !turns.iter().any(|turn| turn.send_id.is_some()) {
        return;
    }
    let records = match load_prompt_rewrites(db, conversation_id).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::hooks",
                conversation_id,
                error = %error,
                "[extensions] could not read the conversation's prompt rewrites"
            );
            Vec::new()
        }
    };
    pair_prompt_rewrites_with(turns, &records);
}

/// The texts of a user's turn, as the user sent them.
fn turn_texts(turn: &MessageTurn) -> Vec<&str> {
    turn.blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => {
                let own = without_handoff(text);
                (!own.is_empty() || text.is_empty()).then_some(own)
            }
            _ => None,
        })
        .collect()
}

fn turn_visible_text(turn: &MessageTurn) -> String {
    turn_texts(turn).join("\n\n")
}

/// `texts` joined, leaving out ONE occurrence per entry of `skip` (a
/// multiset: an attachment projected twice is two entries) — the earliest
/// occurrences, or with `from_end` the latest. A text block the person wrote
/// that happens to equal an attachment's projection is then only left out
/// in place of that attachment's own block, never in addition to it.
fn joined_without(texts: &[&str], skip: &[String], from_end: bool) -> String {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for text in skip {
        *left.entry(text.as_str()).or_default() += 1;
    }
    let mut keep = vec![true; texts.len()];
    let order: Vec<usize> = if from_end {
        (0..texts.len()).rev().collect()
    } else {
        (0..texts.len()).collect()
    };
    for index in order {
        if let Some(count) = left.get_mut(texts[index]) {
            if *count > 0 {
                *count -= 1;
                keep[index] = false;
            }
        }
    }
    texts
        .iter()
        .zip(keep)
        .filter_map(|(text, kept)| kept.then_some(*text))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Whether `record`'s hash agrees with `turn`'s visible text — the
/// consistency check, never the lookup (that is the send id). The hash covers
/// the prompt's text blocks; a transcript read back through the ACP-native
/// projection also shows each resource the prompt carried as a text block (an
/// attachment marker, an embedded context). Those blocks, projected from the
/// record's own attachments, are left out for a second look before the turn
/// is declared not to match.
fn rewrite_matches_turn(record: &PromptRewriteRecord, turn: &MessageTurn) -> bool {
    if record.rewritten_text_sha256 == sha256_hex(&turn_visible_text(turn)) {
        return true;
    }
    let Some(original) = record.original_blocks.as_ref() else {
        return false;
    };
    let attachments: Vec<PromptInputBlock> = original
        .iter()
        .filter(|block| !matches!(block, PromptInputBlock::Text { .. }))
        .cloned()
        .collect();
    let markers: Vec<String> = crate::acp::user_blocks_from_prompt(&attachments)
        .into_iter()
        .filter_map(|block| match block {
            UserMessageBlock::Text { text } => Some(text),
            _ => None,
        })
        .collect();
    if markers.is_empty() {
        return false;
    }
    // The attachments the extensions removed are not in the turn: their
    // markers just find nothing to leave out. Attachments sit after the
    // text they came with or before it; both ends are tried.
    let texts = turn_texts(turn);
    [false, true].into_iter().any(|from_end| {
        record.rewritten_text_sha256 == sha256_hex(&joined_without(&texts, &markers, from_end))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> PromptInputBlock {
        PromptInputBlock::Text { text: t.into() }
    }

    #[test]
    fn admission_agent_bound_suffix_without_frames_is_the_suffix() {
        let suffix = vec![text("brief"), text("operation frame")];
        assert_eq!(agent_bound_suffix(suffix.clone(), Vec::new()), suffix);
        assert!(agent_bound_suffix(Vec::new(), Vec::new()).is_empty());
    }

    #[test]
    fn admission_agent_bound_suffix_puts_frames_ahead_of_the_suffix() {
        let joined = agent_bound_suffix(
            vec![text("operation frame")],
            vec![text("context"), text("send ref")],
        );
        assert_eq!(
            joined,
            vec![text("context"), text("send ref"), text("operation frame")]
        );
    }

    #[test]
    fn admission_steer_wire_blocks_borrow_when_there_are_no_frames() {
        let blocks = vec![text("use the v2 API")];
        let wire = steer_wire_blocks(&blocks, Vec::new());
        assert!(matches!(wire, Cow::Borrowed(_)));
        assert_eq!(&*wire, blocks.as_slice());
        let framed = steer_wire_blocks(&blocks, vec![text("context")]);
        assert_eq!(&*framed, &[text("use the v2 API"), text("context")][..]);
    }

    #[test]
    fn admission_unchanged_sends_the_draft_as_it_came() {
        let draft = vec![text("ship it")];
        let admission = PromptAdmission::unchanged(&draft);
        assert!(admission.is_unchanged());
        assert!(admission.deps.is_empty());
        assert_eq!(admission.display.text, "ship it");
        assert!(rewrite_event("m-1", &admission).is_none());
        let (visible, frames) = admission.into_send_parts();
        assert_eq!(visible, draft);
        assert!(frames.is_empty());
    }

    #[test]
    fn admission_sources_name_their_origin() {
        assert_eq!(PromptSource::user().origin(), Some(&Origin::User));
        assert_eq!(PromptSource::task().origin(), Some(&Origin::Task));
        assert!(!PromptSource::internal().is_admitted());
        let handle = PromptHandle::new("ph-1");
        let source = PromptSource::assistant().superseding([handle.clone()]);
        assert_eq!(source.supersedes(), &[handle][..]);
        assert_eq!(source.origin(), Some(&Origin::Assistant));
        assert_eq!(source.event_origin(), None);
        let instance: InstanceId = "acme.board".parse().unwrap();
        assert_eq!(
            PromptSource::extension(instance.clone()).event_origin(),
            Some(Origin::Extension { instance })
        );
    }

    #[test]
    fn admission_errors_read_as_acp_errors() {
        assert!(matches!(
            AcpError::from(AdmissionError::HandleRejected("used".into())),
            AcpError::PromptHandleRejected(why) if why == "used"
        ));
        assert!(matches!(
            AcpError::from(AdmissionError::Acp(AcpError::NoActiveTurn)),
            AcpError::NoActiveTurn
        ));
        assert!(matches!(
            AcpError::from(AdmissionError::Ext(ExtError::not_implemented("X2"))),
            AcpError::Protocol(_)
        ));
    }

    // ── Plan §7.3 and §11.10 ("提示词各种来源"); X2 ─────────────────────────
    //
    // The tests that need the manager's seams live in the integration binary
    // `tests/ext_x2_seams.rs`, which installs a programmable bridge once for
    // its process (a unit test binary must never install one). These drive
    // the admission itself with the doubles.

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::hooks::{ExtensionText, HookAction};
    use codeg_extension::ids::ActivationRef;
    use codeg_extension::testing::hooks::{
        prompt_denied, prompt_replaced, prompt_with_hidden_context, trace,
    };
    use codeg_extension::testing::{activation, FakeHooks, HookCall};
    use codeg_extension::HookEvent;

    fn ctx() -> AdmissionContext {
        AdmissionContext {
            agent: "claude_code".into(),
            conversation_id: Some(7),
            folder_id: Some(3),
            stops: None,
        }
    }

    fn image(name: &str) -> PromptInputBlock {
        PromptInputBlock::Image {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
            uri: Some(format!("file:///uploads/{name}")),
        }
    }

    fn link(name: &str) -> PromptInputBlock {
        PromptInputBlock::ResourceLink {
            uri: format!("file:///repo/{name}"),
            name: name.into(),
            mime_type: None,
            description: None,
        }
    }

    fn admitted(decision: AdmissionDecision) -> PromptAdmission {
        match decision {
            AdmissionDecision::Admit(admission) => admission,
            AdmissionDecision::Deny(denial) => panic!("unexpectedly denied: {denial:?}"),
        }
    }

    async fn admit(
        hooks: &FakeHooks,
        kind: PromptKind,
        draft: &[PromptInputBlock],
    ) -> PromptAdmission {
        admitted(admit_with(hooks, kind, &PromptSource::user(), draft, &ctx()).await)
    }

    fn last_input(hooks: &FakeHooks) -> PromptBeforeInput {
        match hooks.calls().pop() {
            Some(HookCall::Prompt(input)) => input,
            other => panic!("expected a prompt.before call, got {other:?}"),
        }
    }

    fn texts(blocks: &[PromptInputBlock]) -> Vec<String> {
        blocks
            .iter()
            .filter_map(|block| match block {
                PromptInputBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn publish(gate: &RevocationGate, by: &ActivationRef) {
        gate.publish(by.clone(), || Ok::<(), ExtError>(()))
            .expect("the activation publishes");
    }

    fn revoke(gate: &RevocationGate, by: &ActivationRef) {
        let revocation = gate
            .revoke(&by.instance, &ExpectedActivation::Current)
            .expect("the activation revokes");
        drop(revocation);
    }

    #[tokio::test]
    async fn admission_replace_keeps_attachments_in_order_and_rescrubs_the_separator() {
        let hooks = FakeHooks::new();
        let by = activation("acme.board", "a1");
        hooks.on_prompt(prompt_replaced(&by, "fix \u{1e}PROJ-1 (Login fails)"));
        let draft = vec![
            text("fix PROJ-1"),
            image("shot.png"),
            text("and this"),
            link("main.rs"),
        ];
        let admission = admit(&hooks, PromptKind::Prompt, &draft).await;
        assert_eq!(
            admission.visible,
            vec![
                text("fix PROJ-1 (Login fails)"),
                image("shot.png"),
                link("main.rs"),
            ],
            "one text block where the first was, the attachments in order"
        );
        assert_eq!(admission.original, draft);
        let rewrite = admission.rewrite.as_ref().expect("a visible rewrite");
        assert_eq!(rewrite.extensions, vec![by.instance.clone()]);
        assert_eq!(rewrite.original_text, "fix PROJ-1\n\nand this");

        let input = last_input(&hooks);
        assert_eq!(input.text, "fix PROJ-1\n\nand this");
        assert_eq!(input.kind, PromptKind::Prompt);
        assert_eq!(input.origin, Origin::User);
        assert_eq!(input.agent, "claude_code");
        assert_eq!(input.conversation_id.as_deref(), Some("7"));
        assert_eq!(input.folder_id.as_deref(), Some("3"));
        let attachments: Vec<(&str, PromptAttachmentKind)> = input
            .attachments
            .iter()
            .map(|a| (a.id.as_str(), a.kind))
            .collect();
        assert_eq!(
            attachments,
            vec![
                ("1", PromptAttachmentKind::Image),
                ("2", PromptAttachmentKind::ResourceLink),
            ]
        );
        assert_eq!(input.attachments[1].name.as_deref(), Some("main.rs"));

        // A replacement with no text block in the draft goes first.
        hooks.on_prompt(prompt_replaced(&by, "describe it"));
        let only_image = admit(&hooks, PromptKind::Prompt, &[image("a.png")]).await;
        assert_eq!(
            only_image.visible,
            vec![text("describe it"), image("a.png")]
        );
    }

    #[tokio::test]
    async fn admission_removed_attachments_are_not_sent_and_none_can_be_added() {
        let hooks = FakeHooks::new();
        let by = activation("acme.guard", "a1");
        hooks.on_prompt(PromptHookResult {
            removed_attachments: vec!["1".into(), "9".into()],
            deps: std::iter::once(by.clone()).collect(),
            trace: vec![trace(
                &by,
                HookEvent::PromptBefore,
                HookAction::RemovedAttachments { count: 1 },
            )],
            ..PromptHookResult::default()
        });
        let draft = [text("look"), image("secret.png"), link("main.rs")];
        let admission = admit(&hooks, PromptKind::Prompt, &draft).await;
        assert_eq!(admission.visible, vec![text("look"), link("main.rs")]);
        assert!(admission
            .display
            .blocks
            .iter()
            .all(|block| !matches!(block, UserMessageBlock::Image { .. })));
        assert_eq!(
            admission.rewrite.as_ref().map(|r| r.extensions.clone()),
            Some(vec![by.instance.clone()])
        );
        // Removing everything there is leaves nothing to send: refused.
        hooks.on_prompt(PromptHookResult {
            replace_text: Some("  ".into()),
            removed_attachments: vec!["1".into()],
            deps: std::iter::once(by.clone()).collect(),
            ..PromptHookResult::default()
        });
        let decision = admit_with(
            &*hooks,
            PromptKind::Prompt,
            &PromptSource::user(),
            &[text("x"), image("a.png")],
            &ctx(),
        )
        .await;
        assert!(matches!(decision, AdmissionDecision::Deny(_)));
    }

    #[tokio::test]
    async fn admission_visible_appends_become_text_blocks_in_chain_order() {
        let hooks = FakeHooks::new();
        let a = activation("acme.alpha", "a1");
        let b = activation("acme.beta", "b1");
        hooks.on_prompt(PromptHookResult {
            visible_appends: vec![
                ExtensionText {
                    instance: a.instance.clone(),
                    text: "(alpha: PROJ-1)".into(),
                },
                ExtensionText {
                    instance: b.instance.clone(),
                    text: "(beta: \u{1e}ok)".into(),
                },
            ],
            deps: [a.clone(), b.clone()].into_iter().collect(),
            ..PromptHookResult::default()
        });
        let admission = admit(&hooks, PromptKind::Prompt, &[text("ship it")]).await;
        assert_eq!(
            admission.visible,
            vec![text("ship it"), text("(alpha: PROJ-1)"), text("(beta: ok)")]
        );
        assert_eq!(
            admission.display.text,
            "ship it\n\n(alpha: PROJ-1)\n\n(beta: ok)"
        );
        assert_eq!(
            admission.rewrite.as_ref().map(|r| r.extensions.clone()),
            Some(vec![a.instance.clone(), b.instance.clone()])
        );
        assert!(admission.deps.contains(&a) && admission.deps.contains(&b));
    }

    #[tokio::test]
    async fn admission_hidden_appends_ride_an_extension_context_frame() {
        let hooks = FakeHooks::new();
        let jira = activation("acme.jira", "j1");
        let sentry = activation("acme.sentry", "s1");
        let huge = "x".repeat(MAX_EXTENSION_CONTEXT_BYTES + 100);
        hooks.on_prompt(PromptHookResult {
            hidden_appends: vec![
                ExtensionText {
                    instance: jira.instance.clone(),
                    text: "PROJ-1: Login fails".into(),
                },
                ExtensionText {
                    instance: sentry.instance.clone(),
                    text: huge,
                },
                ExtensionText {
                    instance: jira.instance.clone(),
                    text: "PROJ-2: Logout fails".into(),
                },
            ],
            deps: [jira.clone(), sentry.clone()].into_iter().collect(),
            ..PromptHookResult::default()
        });
        let admission = admit(&hooks, PromptKind::Prompt, &[text("fix login")]).await;
        assert_eq!(
            admission.visible,
            vec![text("fix login")],
            "nothing visible changed"
        );
        assert!(
            admission.rewrite.is_none(),
            "hidden context alone is no rewrite"
        );
        assert_eq!(admission.display.text, "fix login");
        assert_eq!(
            admission.extension_frames.len(),
            2,
            "one frame per extension"
        );
        let frames = texts(&admission.extension_frames);
        let first = agent_mentions::extension_contexts_in(&frames[0]);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].extension, "acme.jira");
        assert_eq!(first[0].body, "PROJ-1: Login fails\n\nPROJ-2: Logout fails");
        let second = agent_mentions::extension_contexts_in(&frames[1]);
        assert_eq!(second[0].extension, "acme.sentry");
        assert_eq!(
            second[0].body.len(),
            MAX_EXTENSION_CONTEXT_BYTES,
            "cut to the budget"
        );

        // On the wire (deltas D12): the frames, then the internal suffix.
        let suffix = agent_bound_suffix(vec![text("brief")], admission.extension_frames.clone());
        assert_eq!(suffix.len(), 3);
        assert_eq!(suffix[2], text("brief"));
        assert_eq!(&suffix[..2], admission.extension_frames.as_slice());
    }

    #[tokio::test]
    async fn admission_scrubs_the_route_separator_from_steers_and_pulled_notes() {
        let hooks = FakeHooks::new();
        for kind in [PromptKind::Steer, PromptKind::Feedback] {
            let admission = admit(&hooks, kind, &[text("use \u{1e}the v2 API")]).await;
            let input = last_input(&hooks);
            assert_eq!(input.kind, kind);
            assert_eq!(
                input.text, "use the v2 API",
                "the hooks never see the separator"
            );
            assert_eq!(admission.visible, vec![text("use the v2 API")]);
            assert!(
                admission.rewrite.is_none(),
                "the scrub itself is no rewrite"
            );
        }
        let by = activation("acme.board", "a1");
        hooks.on_prompt(PromptHookResult {
            visible_appends: vec![ExtensionText {
                instance: by.instance.clone(),
                text: "\u{1e}(PROJ-1)\u{1e}".into(),
            }],
            deps: std::iter::once(by).collect(),
            ..PromptHookResult::default()
        });
        let admission = admit(&hooks, PromptKind::Steer, &[text("go")]).await;
        assert_eq!(admission.visible, vec![text("go"), text("(PROJ-1)")]);
    }

    #[tokio::test]
    async fn admission_leaves_a_receipts_operation_frame_intact() {
        let hooks = FakeHooks::new();
        let by = activation("acme.jira", "j1");
        hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
        let admission = admit(&hooks, PromptKind::Prompt, &[text("follow up")]).await;
        let operation = agent_mentions::render_operation_frame("pa-0123abc").expect("an op frame");
        let suffix = agent_bound_suffix(vec![text(&operation)], admission.extension_frames.clone());
        assert_eq!(
            suffix.last(),
            Some(&text(&operation)),
            "byte-identical and last"
        );
        let wire = texts(&suffix).concat();
        assert_eq!(
            agent_mentions::operation_ids_in(&wire),
            vec!["pa-0123abc".to_string()]
        );
        assert_eq!(agent_mentions::extension_contexts_in(&wire).len(), 1);
    }

    #[tokio::test]
    async fn admission_display_copy_is_projected_from_the_approved_blocks() {
        let hooks = FakeHooks::new();
        let by = activation("acme.board", "a1");
        hooks.on_prompt(prompt_replaced(&by, "fix PROJ-1 (Login fails)"));
        let admission = admit(
            &hooks,
            PromptKind::Prompt,
            &[text("fix it"), image("a.png")],
        )
        .await;
        assert_eq!(
            admission.display.blocks,
            crate::acp::types::user_blocks_from_prompt(&admission.visible)
        );
        assert_eq!(
            admission.display,
            PromptDisplayCopy::of_blocks(&admission.visible)
        );
        assert_eq!(admission.display.text, "fix PROJ-1 (Login fails)");
    }

    #[tokio::test]
    async fn admission_rewrite_records_the_original_and_a_send_ref_frame() {
        use crate::db::test_helpers;
        let hooks = FakeHooks::new();
        let by = activation("acme.board", "a1");
        hooks.on_prompt(prompt_replaced(&by, "fix PROJ-1 (Login fails)"));
        let admission = admit(
            &hooks,
            PromptKind::Prompt,
            &[text("fix it"), image("a.png")],
        )
        .await;
        let rewrite = admission.rewrite.clone().expect("rewritten");
        let wire = texts(&admission.extension_frames).concat();
        assert_eq!(
            agent_mentions::send_ref_ids_in(&wire),
            vec![rewrite.send_id.clone()]
        );
        assert_eq!(
            rewrite.rewritten_text_sha256,
            sha256_hex("fix PROJ-1 (Login fails)")
        );
        assert_eq!(rewrite.rewritten_text_sha256.len(), 64);
        // The event echoes it under the prompt's own message id.
        match rewrite_event("optimistic-1", &admission) {
            Some(AcpEvent::PromptRewritten {
                message_id,
                display,
                send_id,
                extensions,
            }) => {
                assert_eq!(message_id, "optimistic-1");
                assert_eq!(display, admission.display);
                assert_eq!(send_id, rewrite.send_id);
                assert_eq!(extensions, vec![by.instance.clone()]);
            }
            other => panic!("expected a PromptRewritten event, got {other:?}"),
        }

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/x2-rewrites").await;
        let conversation_id = test_helpers::seed_conversation(
            &db,
            folder_id,
            crate::models::agent::AgentType::ClaudeCode,
        )
        .await;
        let record = rewrite_record(conversation_id, &admission).expect("a record");
        assert_eq!(record.original_text, "fix it");
        let kept_blocks = record
            .original_blocks
            .clone()
            .expect("attachments keep the draft");
        assert!(matches!(
            &kept_blocks[1],
            PromptInputBlock::Image { data, .. } if data.is_empty()
        ));
        record_prompt_rewrite(&db.conn, &record)
            .await
            .expect("recorded");

        let all = load_prompt_rewrites(&db.conn, conversation_id)
            .await
            .expect("loaded");
        assert_eq!(all.len(), 1);
        let row = &all[0];
        assert_eq!(row.send_id, rewrite.send_id);
        assert_eq!(row.rewritten_text_sha256, rewrite.rewritten_text_sha256);
        assert_eq!(row.original_text, "fix it");
        assert_eq!(row.extensions, vec![by.instance.clone()]);
        assert_eq!(row.original_blocks, record.original_blocks);
        let one = load_prompt_rewrite(&db.conn, conversation_id, &rewrite.send_id)
            .await
            .expect("loaded");
        assert_eq!(one.map(|r| r.original_text), Some("fix it".to_string()));
        assert!(load_prompt_rewrite(&db.conn, conversation_id, "sr-other")
            .await
            .expect("loaded")
            .is_none());
    }

    fn user_turn(text: &str, send_id: Option<&str>) -> MessageTurn {
        MessageTurn {
            id: "turn-1".into(),
            role: TurnRole::User,
            blocks: vec![ContentBlock::Text { text: text.into() }],
            timestamp: chrono::Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
            send_id: send_id.map(str::to_string),
            extension_appended: Vec::new(),
        }
    }

    #[test]
    fn admission_reload_pairs_a_turn_with_its_rewrite_by_send_id() {
        let record = PromptRewriteRecord {
            conversation_id: 7,
            send_id: "sr-1".into(),
            rewritten_text_sha256: sha256_hex("fix PROJ-1 (Login fails)"),
            original_text: "fix it".into(),
            original_blocks: None,
            extensions: vec![activation("acme.board", "a1").instance],
            created_at: chrono::Utc::now(),
        };
        let mut turns = [
            user_turn("fix PROJ-1 (Login fails)", Some("sr-1")),
            // The same rewritten text, but no frame came back: no guessing.
            user_turn("fix PROJ-1 (Login fails)", None),
            // Its frame, but not its text: the hash check drops the marker.
            user_turn("something else", Some("sr-1")),
            // A send id with no row.
            user_turn("fix PROJ-1 (Login fails)", Some("sr-gone")),
        ];
        pair_prompt_rewrites_with(&mut turns, std::slice::from_ref(&record));
        let ids: Vec<Option<&str>> = turns.iter().map(|t| t.send_id.as_deref()).collect();
        assert_eq!(ids, vec![Some("sr-1"), None, None, None]);

        // The message began a new session, which was told the conversation first.
        let told = "This conversation continues from an earlier session (with Codex). …\n\n\
                    [end of the earlier conversation]";
        let mut joined = user_turn(
            &format!("{told}\n\nfix PROJ-1 (Login fails)"),
            Some("sr-1"),
        );
        let mut apart = user_turn("fix PROJ-1 (Login fails)", Some("sr-1"));
        let handoff = ContentBlock::Text { text: told.into() };
        apart.blocks.insert(0, handoff);
        for turn in [&mut joined, &mut apart] {
            pair_prompt_rewrites_with(std::slice::from_mut(turn), std::slice::from_ref(&record));
            assert_eq!(turn.send_id.as_deref(), Some("sr-1"));
        }
    }

    #[test]
    fn admission_handle_is_one_shot_and_bound_to_its_conversation() {
        let now = Instant::now();
        let mut admission = PromptAdmission::unchanged(&[text("queued")]);
        admission.source = PromptSource::user();
        let handle = retain_prompt(admission.clone(), "conn-x2-handle", Some(7), false);
        let foreign = take_handle(&handle, "conn-x2-handle", Some(8), now);
        assert!(matches!(foreign, Err(AdmissionError::HandleRejected(_))));
        // A send into a fresh row is not its conversation either.
        let unnamed = take_handle(&handle, "conn-x2-other", None, now);
        assert!(matches!(unnamed, Err(AdmissionError::HandleRejected(_))));
        let taken =
            take_handle(&handle, "conn-x2-other", Some(7), now).expect("its own conversation");
        assert_eq!(taken.retained.original, vec![text("queued")]);
        assert_eq!(taken.retained.kind, PromptKind::Prompt);
        assert!(matches!(
            take_handle(&handle, "conn-x2-handle", Some(7), now),
            Err(AdmissionError::HandleRejected(_))
        ));
        // A handle with no conversation stays on its own connection.
        let loose = retain_prompt(admission.clone(), "conn-x2-handle", None, false);
        assert!(matches!(
            take_handle(&loose, "conn-x2-other", None, now),
            Err(AdmissionError::HandleRejected(_))
        ));
        assert!(take_handle(&loose, "conn-x2-handle", None, now).is_ok());
        // Put back when the send it was taken for does not go out.
        let reserved = retain_prompt(admission.clone(), "conn-x2-handle", Some(7), false);
        let kept = take_handle(&reserved, "conn-x2-handle", Some(7), now).expect("taken");
        drop(HandleReservation { kept: Some(kept) });
        let kept = take_handle(&reserved, "conn-x2-handle", Some(7), now).expect("put back");
        let mut used = HandleReservation { kept: Some(kept) };
        used.consume();
        drop(used);
        assert!(take_handle(&reserved, "conn-x2-handle", Some(7), now).is_err());
        // Expired.
        let stale = retain_prompt(admission.clone(), "conn-x2-handle", Some(7), false);
        let later = now + PROMPT_HANDLE_TTL + Duration::from_secs(1);
        assert!(matches!(
            take_handle(&stale, "conn-x2-handle", Some(7), later),
            Err(AdmissionError::HandleRejected(_))
        ));
        // Released.
        let released = retain_prompt(admission, "conn-x2-handle", Some(7), false);
        release_prompt_handles(std::slice::from_ref(&released));
        assert!(matches!(
            take_handle(&released, "conn-x2-handle", Some(7), Instant::now()),
            Err(AdmissionError::HandleRejected(_))
        ));
        // An extension's prompt is never kept under a handle.
        let mut from_extension = PromptAdmission::unchanged(&[text("x")]);
        from_extension.source = PromptSource::extension(activation("acme.board", "a1").instance);
        assert!(reroute_prompt(Some(from_extension), "conn-x2-handle", Some(7)).is_none());
        assert!(reroute_prompt(None, "conn-x2-handle", Some(7)).is_none());
    }

    #[tokio::test]
    async fn admission_pull_feedback_keeps_display_wire_and_original_apart() {
        let hooks = FakeHooks::new();
        let gate = RevocationGate::new();
        let by = activation("acme.jira", "j1");
        publish(&gate, &by);
        hooks.on_prompt(PromptHookResult {
            visible_appends: vec![ExtensionText {
                instance: by.instance.clone(),
                text: "(PROJ-1)".into(),
            }],
            hidden_appends: vec![ExtensionText {
                instance: by.instance.clone(),
                text: "PROJ-1: Login fails".into(),
            }],
            deps: std::iter::once(by.clone()).collect(),
            ..PromptHookResult::default()
        });
        let admission = admit(&hooks, PromptKind::Feedback, &[text("use v2")]).await;
        // The display copy is what the note records and shows.
        assert_eq!(admission.display.text, "use v2\n\n(PROJ-1)");
        assert_eq!(admission.original, vec![text("use v2")]);
        retain_pending_feedback("conn-x2-pull", "note-1", admission.clone());
        let pending = vec![PendingFeedback {
            id: "note-1".into(),
            text: admission.display.text.clone(),
            created_at: chrono::Utc::now(),
        }];
        let handed = recheck_pending_feedback_with(&*hooks, &gate, "conn-x2-pull", pending).await;
        assert_eq!(handed.len(), 1);
        assert!(handed[0].text.starts_with("use v2\n\n(PROJ-1)\n\n"));
        let contexts = agent_mentions::extension_contexts_in(&handed[0].text);
        assert_eq!(contexts[0].body, "PROJ-1: Login fails");
        forget_pending_feedback("conn-x2-pull", ["note-1"]);
    }

    #[tokio::test]
    async fn admission_listener_rechecks_activations_before_handing_feedback() {
        let hooks = FakeHooks::new();
        let gate = RevocationGate::new();
        let first = activation("acme.jira", "j1");
        publish(&gate, &first);
        hooks.on_prompt(prompt_with_hidden_context(&first, "stale context"));
        let admission = admit(&hooks, PromptKind::Feedback, &[text("use v2")]).await;
        retain_pending_feedback("conn-x2-listen", "kept", admission);
        let pending = || {
            vec![
                PendingFeedback {
                    id: "kept".into(),
                    text: "use v2".into(),
                    created_at: chrono::Utc::now(),
                },
                PendingFeedback {
                    id: "plain".into(),
                    text: "not admitted".into(),
                    created_at: chrono::Utc::now(),
                },
            ]
        };
        let calls = hooks.call_count(HookEvent::PromptBefore);
        let handed =
            recheck_pending_feedback_with(&*hooks, &gate, "conn-x2-listen", pending()).await;
        assert_eq!(
            hooks.call_count(HookEvent::PromptBefore),
            calls,
            "still current: no re-run"
        );
        assert!(handed[0].text.contains("stale context"));
        assert_eq!(handed[1].text, "not admitted");

        // The extension is reloaded: the note is admitted again from its
        // original, and the revoked activation's text never goes out.
        revoke(&gate, &first);
        let second = activation("acme.jira", "j2");
        publish(&gate, &second);
        hooks.on_prompt(prompt_with_hidden_context(&second, "fresh context"));
        let handed =
            recheck_pending_feedback_with(&*hooks, &gate, "conn-x2-listen", pending()).await;
        assert_eq!(hooks.call_count(HookEvent::PromptBefore), calls + 1);
        let ids: Vec<&str> = handed.iter().map(|note| note.id.as_str()).collect();
        assert_eq!(ids, vec!["kept", "plain"], "same ids, same order");
        assert!(handed[0].text.contains("fresh context"));
        assert!(!handed[0].text.contains("stale context"));
        assert_eq!(last_input(&hooks).kind, PromptKind::Feedback);
        assert_eq!(last_input(&hooks).text, "use v2");

        // Refused on re-admission: left out, and not asked again.
        revoke(&gate, &second);
        let third = activation("acme.jira", "j3");
        publish(&gate, &third);
        hooks.on_prompt(prompt_denied(&third, "no"));
        let handed =
            recheck_pending_feedback_with(&*hooks, &gate, "conn-x2-listen", pending()).await;
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].id, "plain");
        let asked = hooks.call_count(HookEvent::PromptBefore);
        let handed =
            recheck_pending_feedback_with(&*hooks, &gate, "conn-x2-listen", pending()).await;
        assert_eq!(handed.len(), 1);
        assert_eq!(hooks.call_count(HookEvent::PromptBefore), asked);
        forget_connection("conn-x2-listen");
    }

    #[test]
    fn admission_gone_connections_are_only_remembered_while_a_note_is_submitted() {
        // Without a bridge nothing is admitted, so no submission is counted.
        assert!(!admits_prompts());
        assert!(note_submission().is_none());

        // No submission in progress: an ended connection is not remembered.
        forget_connection("conn-gone-idle");
        assert!(!lock(&GONE).contains("conn-gone-idle"));

        // One in progress: remembered, and a note its admission then keeps
        // for the gone connection is refused.
        let submission = NoteSubmission::begin();
        forget_connection("conn-gone-busy");
        assert!(lock(&GONE).contains("conn-gone-busy"));
        retain_pending_feedback(
            "conn-gone-busy",
            "late",
            PromptAdmission::unchanged(&[text("late note")]),
        );
        let key = ("conn-gone-busy".to_string(), "late".to_string());
        assert!(!lock(&NOTES).contains_key(&key));

        // The last submission ended: forgotten.
        drop(submission);
        assert!(!lock(&GONE).contains("conn-gone-busy"));
    }

    #[test]
    fn admission_commit_runs_the_effect_only_while_every_activation_holds() {
        let gate = RevocationGate::new();
        let by = activation("acme.board", "a1");
        publish(&gate, &by);
        let deps: HookDeps = std::iter::once(by.clone()).collect();
        assert!(deps_current(&gate, &deps));
        assert_eq!(commit_in(&gate, &deps, || 7).expect("current"), 7);
        revoke(&gate, &by);
        assert!(!deps_current(&gate, &deps));
        let mut ran = false;
        let refused = commit_in(&gate, &deps, || ran = true);
        assert!(matches!(refused, Err(AdmissionError::Revoked(_))));
        assert!(!ran, "a revoked result is never used");
        // No dependency: always runs.
        assert_eq!(
            commit_in(&gate, &HookDeps::new(), || 1).expect("no deps"),
            1
        );
        assert_eq!(commit_admitted(None, || 2).expect("no admission"), 2);
    }

    #[test]
    fn prompt_admission_a_stop_since_the_attempt_began_voids_it() {
        let mut state = crate::acp::session_state::SessionState::new(
            "c-stop".to_string(),
            crate::models::agent::AgentType::ClaudeCode,
            None,
            "main".to_string(),
            None,
        );
        let mut admitted =
            PromptAdmission::unchanged(&[PromptInputBlock::Text { text: "hi".into() }]);
        // Nothing admitted it: a stop never voids it.
        state.admission_cancels = 3;
        assert!(!stopped_since_admitted(&admitted, &state));
        // Admitted at stop count 3: void once the count moves.
        admitted.context.stops = Some(3);
        assert!(!stopped_since_admitted(&admitted, &state));
        state.admission_cancels = 4;
        assert!(stopped_since_admitted(&admitted, &state));
        let denial = stopped_denial();
        assert!(denial.cancelled);
        assert_eq!(denial.extension, None);
    }
}

#[cfg(test)]
mod stop_tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use codeg_extension::hooks::{
        ExtensionHooks, HostToolBeforeInput, HostToolHookResult, PermissionHookResult,
        PermissionRequestInput, PromptBeforeInput, PromptHookResult, SessionOpenHookResult,
        SessionOpenInput,
    };
    use codeg_extension::{HookEvent, InstanceId};

    use super::*;
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::EventEmitter;

    /// A `prompt.before` chain that never answers (a hung extension within
    /// its time).
    struct StuckHooks;

    #[async_trait]
    impl ExtensionHooks for StuckHooks {
        fn enabled(&self) -> bool {
            true
        }
        fn handles(&self, _event: HookEvent) -> bool {
            true
        }
        fn auto_answer_permissions(&self, _instance: &InstanceId) -> bool {
            false
        }
        async fn session_open_before(&self, _input: SessionOpenInput) -> SessionOpenHookResult {
            SessionOpenHookResult::default()
        }
        async fn prompt_before(&self, _input: PromptBeforeInput) -> PromptHookResult {
            std::future::pending().await
        }
        async fn permission_request(&self, _input: PermissionRequestInput) -> PermissionHookResult {
            PermissionHookResult::default()
        }
        async fn host_tool_before(&self, _input: HostToolBeforeInput) -> HostToolHookResult {
            HostToolHookResult::default()
        }
    }

    async fn manager_with(conn: &str) -> ConnectionManager {
        let manager = ConnectionManager::new();
        manager
            .insert_test_connection(conn, AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        manager
    }

    fn context(stops: Option<u64>) -> AdmissionContext {
        AdmissionContext {
            agent: "claude_code".into(),
            conversation_id: None,
            folder_id: None,
            stops,
        }
    }

    /// What `ConnectionManager::send_cancel` does to the session's state.
    async fn stop(manager: &ConnectionManager, conn: &str) {
        let state = manager.get_state(conn).await.expect("state");
        let mut s = state.write().await;
        s.admission_cancels = s.admission_cancels.wrapping_add(1);
        s.admission_stopped.notify_waiters();
    }

    #[tokio::test]
    async fn prompt_admission_a_stop_ends_a_hung_chain_at_once() {
        let manager = manager_with("c-stop").await;
        let draft = [PromptInputBlock::Text { text: "hi".into() }];
        let source = PromptSource::user();
        let admission = context(Some(0));
        let admitting = admit_until_stopped(
            &manager,
            "c-stop",
            &StuckHooks,
            PromptKind::Prompt,
            &source,
            &draft,
            &admission,
        );
        let stopping = async {
            tokio::task::yield_now().await;
            stop(&manager, "c-stop").await;
        };
        let (decision, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(admitting, stopping)
        })
        .await
        .expect("the stop ends the admission");
        match decision {
            AdmissionDecision::Deny(denial) => assert!(denial.cancelled),
            other => panic!("expected the stopped denial, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn prompt_admission_a_stop_before_the_wait_still_counts() {
        let manager = manager_with("c-early").await;
        // Stopped after the attempt began (count 0), before the chain runs.
        stop(&manager, "c-early").await;
        let draft = [PromptInputBlock::Text { text: "hi".into() }];
        let source = PromptSource::user();
        let decision = tokio::time::timeout(
            Duration::from_secs(5),
            admit_until_stopped(
                &manager,
                "c-early",
                &StuckHooks,
                PromptKind::Prompt,
                &source,
                &draft,
                &context(Some(0)),
            ),
        )
        .await
        .expect("answered without waiting for the chain");
        assert!(matches!(decision, AdmissionDecision::Deny(denial) if denial.cancelled));
    }

    #[tokio::test]
    async fn prompt_admission_without_a_stop_waits_for_the_chain() {
        let manager = manager_with("c-wait").await;
        let draft = [PromptInputBlock::Text { text: "hi".into() }];
        let source = PromptSource::user();
        // Nothing stops it: still waiting for the hung chain.
        let waited = tokio::time::timeout(
            Duration::from_millis(50),
            admit_until_stopped(
                &manager,
                "c-wait",
                &StuckHooks,
                PromptKind::Prompt,
                &source,
                &draft,
                &context(Some(0)),
            ),
        )
        .await;
        assert!(waited.is_err());
        // An admission no stop applies to (`stops: None`) never ends on one.
        stop(&manager, "c-wait").await;
        let waited = tokio::time::timeout(
            Duration::from_millis(50),
            admit_until_stopped(
                &manager,
                "c-wait",
                &StuckHooks,
                PromptKind::Prompt,
                &source,
                &draft,
                &context(None),
            ),
        )
        .await;
        assert!(waited.is_err());
    }
}
