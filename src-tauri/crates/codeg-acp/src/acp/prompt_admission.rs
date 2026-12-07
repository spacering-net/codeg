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
//! input built, no extra lock, no extra `.await`. That is also why a rerouted
//! prompt can only carry a handle while extensions are on: without an
//! admission there is nothing to keep.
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
use std::time::{Duration, Instant};

use codeg_extension::hooks::{HookDeps, HookTraceEntry};
use codeg_extension::{ExtError, InstanceId};
use sea_orm::DatabaseConnection;

use crate::acp::error::AcpError;
use crate::acp::feedback::PendingFeedback;
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{
    AcpEvent, PromptDenial, PromptDisplayCopy, PromptHandle, PromptInputBlock, PromptReroute,
};

pub use codeg_extension::hooks::{Origin, PromptKind};

/// How long a one-shot handle's kept original and admission live when nothing
/// sends or releases it (a queue row closed with its window, a caller that
/// read a reroute as `TurnInProgress`). The composer resends a queued row as
/// soon as the turn ends, so a day only bounds what is never coming back.
pub const PROMPT_HANDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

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
}

impl PromptSource {
    fn of(origin: Origin) -> Self {
        Self {
            origin: Some(origin),
            supersedes: Vec::new(),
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

    /// The origin the send's `UserMessage` and `UserPromptSent` events carry
    /// (deltas D4): an extension's, so every viewer can tell which extension
    /// sent it; `None` for every other source, whose events stay as they were.
    pub fn event_origin(&self) -> Option<Origin> {
        match &self.origin {
            Some(origin @ Origin::Extension { .. }) => Some(origin.clone()),
            _ => None,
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
    /// The draft as the caller hands it over, already scrubbed of the route
    /// separator; uploaded images are still `file://` markers (hydration runs
    /// after admission).
    pub blocks: &'a [PromptInputBlock],
    /// The folder the caller names, if any (the connection's own otherwise).
    pub folder_id: Option<i32>,
    /// The conversation row the caller names, if any (the connection's bound
    /// row otherwise).
    pub conversation_id: Option<i32>,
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
    /// The draft as it came in, kept for re-admission.
    pub original: Vec<PromptInputBlock>,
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
}

impl From<AdmissionError> for AcpError {
    fn from(error: AdmissionError) -> Self {
        match error {
            AdmissionError::Acp(error) => error,
            AdmissionError::HandleRejected(why) => AcpError::PromptHandleRejected(why),
            AdmissionError::Ext(error) => AcpError::protocol(error.to_string()),
            AdmissionError::Db(error) => AcpError::protocol(error.to_string()),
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
    // NOT_IMPLEMENTED(X2)
    let _ = manager;
    Ok(AdmissionDecision::Admit(PromptAdmission::unchanged(
        request.blocks,
    )))
}

/// A prompt that was admitted and then found a turn running — the prompt
/// lock's early check, or the send gate in `send_prompt_inner` — kept under a
/// fresh one-shot handle for the composer to queue (plan §7.3 "转道").
/// `None` when there is nothing to keep (no admission ran): the caller then
/// fails with `TurnInProgress`, as it always did. Synchronous: safe under the
/// prompt lock.
pub fn reroute_prompt(
    admission: Option<PromptAdmission>,
    conn_id: &str,
    conversation_id: Option<i32>,
) -> Option<PromptReroute> {
    // NOT_IMPLEMENTED(X2)
    let _ = (admission, conn_id, conversation_id);
    None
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
    // NOT_IMPLEMENTED(X2)
    let _ = (admission, conn_id);
    PromptReroute {
        handle: None,
        display,
    }
}

/// Keep a pull-channel note's admission beside the queued note (plan §7.3
/// "MCP 拉取式反馈"): the note itself carries the display copy; the wire
/// payload (approved text plus its extension context frame), the original and
/// the activations stay here, keyed by the note's id, until the agent reads it
/// or the turn's notes are cleared. Synchronous: called right after the gated
/// emit that queued the note.
pub fn retain_pending_feedback(conn_id: &str, feedback_id: &str, admission: PromptAdmission) {
    // NOT_IMPLEMENTED(X2)
    let _ = (conn_id, feedback_id, admission);
}

/// What a send by `handle` stands for (`acp_prompt` with `promptHandle`,
/// `ConnectionManager::send_prompt_by_handle`): the kept admission when every
/// activation it depends on is still current, else the kept original admitted
/// again. Takes the handle: a second use is rejected. A handle bound to
/// another conversation, unknown, used or expired is
/// [`AdmissionError::HandleRejected`]. Runs where [`admit_prompt`] does.
pub async fn resolve_prompt_handle(
    manager: &ConnectionManager,
    conn_id: &str,
    conversation_id: Option<i32>,
    handle: &PromptHandle,
) -> Result<AdmissionDecision, AdmissionError> {
    // NOT_IMPLEMENTED(X2)
    let _ = (manager, conn_id, conversation_id, handle);
    Err(ExtError::not_implemented("X2").into())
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
    // NOT_IMPLEMENTED(X2)
    let _ = (manager, conn_id, feedback_id);
    Err(ExtError::not_implemented("X2").into())
}

/// Drop what `handles` keep (a queued row cancelled, a superseding send
/// admitted). Unknown handles are ignored.
pub fn release_prompt_handles(handles: &[PromptHandle]) {
    // NOT_IMPLEMENTED(X2)
    let _ = handles;
}

/// Whether every activation `admission` depends on is still current — the
/// re-check after the prompt lock is taken (plan §7.3 "准入阶段" 3). A
/// snapshot: the use itself goes through [`commit_admitted`].
pub fn still_current(admission: &PromptAdmission) -> bool {
    // NOT_IMPLEMENTED(X2)
    let _ = admission;
    true
}

/// Admit `retained`'s original again, as the send it was kept for (a handle
/// whose activations changed, a pulled note whose did).
pub async fn readmit(
    manager: &ConnectionManager,
    retained: &RetainedPrompt,
) -> Result<AdmissionDecision, AdmissionError> {
    // NOT_IMPLEMENTED(X2)
    let _ = (manager, retained);
    Err(ExtError::not_implemented("X2").into())
}

/// Use an admission's result inside the revocation gate (plan §7.1): check
/// that its activations are current, run `effect`, register the use — one
/// critical section. `effect` is synchronous (the enqueue); a revoked
/// activation runs nothing and fails, and the caller admits again. Without an
/// admission, or with one no extension took part in, it just runs `effect`.
pub fn commit_admitted<T>(
    admission: Option<&PromptAdmission>,
    effect: impl FnOnce() -> T,
) -> Result<T, AdmissionError> {
    // NOT_IMPLEMENTED(X2)
    let _ = admission;
    Ok(effect())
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

// ---------------------------------------------------------------------------
// Seam in the delegation listener
// ---------------------------------------------------------------------------

/// The pending notes as the agent is handed them (plan §7.3: the broker checks
/// again before it hands feedback over): each note kept by
/// [`retain_pending_feedback`] gets its wire payload, after its activations
/// are checked — admitted again from the original when they changed. Notes
/// with nothing kept go as they are. Same ids, same order: `_commit_ids` stay
/// the note ids. Call only when [`enabled`]; holds no lock.
pub async fn recheck_pending_feedback(
    conn_id: &str,
    pending: Vec<PendingFeedback>,
) -> Vec<PendingFeedback> {
    // NOT_IMPLEMENTED(X2)
    let _ = conn_id;
    pending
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

/// Store a rewritten prompt's original. Written when the rewritten prompt is
/// admitted into a bound conversation, keyed by `(conversation_id, send_id)`.
pub async fn record_prompt_rewrite(
    db: &DatabaseConnection,
    record: &PromptRewriteRecord,
) -> Result<(), AdmissionError> {
    // NOT_IMPLEMENTED(X2)
    let _ = (db, record);
    Err(ExtError::not_implemented("X2").into())
}

/// Every rewrite kept for `conversation_id`, oldest first — for a history
/// reload, which pairs each with its turn by the send id read off the turn's
/// `send-ref v1` frame (`agent_mentions::send_ref_ids_in`), never by text.
pub async fn load_prompt_rewrites(
    db: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<PromptRewriteRecord>, AdmissionError> {
    // NOT_IMPLEMENTED(X2)
    let _ = (db, conversation_id);
    Err(ExtError::not_implemented("X2").into())
}

/// The rewrite `send_id` names in `conversation_id` ("view original").
pub async fn load_prompt_rewrite(
    db: &DatabaseConnection,
    conversation_id: i32,
    send_id: &str,
) -> Result<Option<PromptRewriteRecord>, AdmissionError> {
    // NOT_IMPLEMENTED(X2)
    let _ = (db, conversation_id, send_id);
    Err(ExtError::not_implemented("X2").into())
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

    // ── Plan §7.3 and §11.10 ("提示词各种来源", "慢钩子"); X2 ──────────────

    #[test]
    #[ignore = "X2: pending"]
    fn admission_is_skipped_entirely_while_extensions_are_off() {
        // A programmable fake `ExtensionHooks` with `enabled() == false`
        // installed through `ext_bridge`: no `prompt_before` call for a send
        // from any entry point, a steer or a pull note; outcomes are
        // `Admitted` / `Submitted` exactly as before, and a steer that finds no
        // turn is `Rerouted` with `handle: None`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_runs_before_any_state_change() {
        // A denying hook on an edited (rewind) send into an unlinked
        // connection: `Denied` comes back, the agent saw no `_session/rewind`,
        // no conversation row was created or linked, the row is not
        // `InProgress`, no `UserMessage` / `ConversationLinked` was emitted,
        // `turn_in_flight` is false.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_runs_without_the_prompt_lock() {
        // A hook that parks until released: while it is parked a fork and a
        // "move conversation" on the same connection (both take the prompt
        // lock) complete; the parked send then proceeds and re-checks
        // `turn_in_flight` under the lock.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_keeps_the_turn_in_flight_invariant() {
        // Drop a send future at every await point after admission (cancel
        // injection): `turn_in_flight` is never left `true` without a queued
        // `Prompt`, and the result is used through `commit_admitted` inside
        // the send gate with no await between the flag and the enqueue.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_readmits_when_an_activation_changed_under_the_lock() {
        // The hook's extension is revoked between admission and the prompt
        // lock: `still_current` is false, the send admits again (second
        // `prompt_before` call) and goes out with the second result; the
        // revoked activation's appended text is not on the wire.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_denied_send_returns_denied_and_changes_nothing() {
        // `deny {reason}` on a UI send: `PromptSendOutcome::Denied` with the
        // reason and the denying instance; no command on the channel; the
        // trace is recorded as visible activity in the conversation.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_replace_keeps_attachments_in_order_and_rescrubs_the_separator() {
        // `replace` with text containing U+001E: the text blocks become one
        // block at the first text block's place, the separator is stripped
        // again, image/resource blocks keep their order.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_removed_attachments_are_not_sent_and_none_can_be_added() {
        // `removeAttachments: [id]` drops exactly that block from the wire and
        // from the display copy; an output naming an unknown id adds nothing.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_visible_appends_become_text_blocks_in_chain_order() {
        // Two extensions each appending visible text: two text blocks after
        // the prompt, in extension id order, in the wire payload, the
        // `UserMessage` and the display copy.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_hidden_appends_ride_an_extension_context_frame() {
        // A hidden append: one `extension-context v1` frame per extension in
        // `extension_frames`, on the wire in the D12 order (visible blocks →
        // route frames → extension-context → send-ref → `internal_suffix`),
        // absent from the `UserMessage`, the row, the ledger and the title
        // seed; over 32 KB per extension is cut to the budget.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_scrubs_the_route_separator_from_steers_and_pulled_notes() {
        // Deltas D6: a steer and a pull note whose text carries U+001E reach
        // the hooks and the wire without it, as a prompt's already do; so does
        // any visible text a hook produced.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_leaves_a_receipts_operation_frame_intact() {
        // An assistant follow-up with a receipt and a hidden append: the
        // operation frame is byte-identical and still first in the suffix,
        // `ReceiptVia::UserMessageEcho` still fires from the agent's echo.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_display_copy_is_projected_from_the_approved_blocks() {
        // The `UserMessage` blocks and `PromptAdmission::display` both equal
        // `user_blocks_from_prompt(approved visible blocks)`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_rewrite_echoes_the_same_message_id_with_the_approved_copy() {
        // A rewrite of a UI send with clientMessageId `optimistic-1`: the
        // `UserMessage` and the `PromptRewritten` event both carry
        // `optimistic-1`; the event's display is the approved copy, its
        // extensions the rewriting instances in chain order.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_rewrite_records_the_original_and_a_send_ref_frame() {
        // The rewritten send carries a `send-ref v1` frame with the event's
        // send id, and `prompt_rewrites` holds `(conversation, send id, sha256
        // of the rewritten visible text, original text, extensions)`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_reload_pairs_a_turn_with_its_rewrite_by_send_id() {
        // After a reload the parsed turn's send id (read before the frames are
        // stripped) finds its row; a second turn with the same rewritten text
        // but no frame gets no marker (no guessing by text); a hash mismatch
        // drops the marker.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_an_extensions_prompt_names_it_in_its_echo() {
        // Deltas D4: a send with `PromptSource::extension(instance)` emits its
        // `UserMessage` and `UserPromptSent` with `origin` set to that
        // extension; a UI send's events serialize without an `origin` key.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_each_source_carries_its_origin() {
        // `prompt_before` sees the right origin for: the UI (Tauri and web,
        // plain and edited), automation, board launch / compaction / guidance,
        // IM linked and unlinked, assistant delivery / flush / compaction /
        // dispatch / follow-up / guidance, delegation first and resume, CLI
        // runs, and an extension's `conversations/sendPrompt`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_one_shot_prompts_are_not_admitted() {
        // `one_shot::run` (commit message, PR text) sends with
        // `PromptSource::internal()`: no `prompt_before` call even when an
        // extension handles `prompt.before`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_steer_is_admitted_before_the_precheck() {
        // A native steer: `prompt_before` runs with kind `steer` before the
        // turn precheck and before hydration; the `Steer` command carries the
        // admission's frames, which follow the blocks on the
        // `_session/steering` wire (`steer_wire_blocks`) and in the custom
        // agent transcript (`record_steer`).
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_steer_prompt_required_reroutes_with_a_handle() {
        // The adapter answers `promptRequired`: the outcome is `Rerouted` with
        // a handle and the approved display copy; sending the handle starts a
        // turn with the kept admission (no second `prompt_before`).
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_steer_on_an_idle_loop_reroutes_with_a_handle() {
        // The loop's idle arm (and a `turns_completed` mismatch) answers
        // `NoActiveTurn` after admission: `Rerouted` with a handle, not an
        // error.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_prompt_finding_a_turn_running_reroutes_with_a_handle() {
        // Two admitted sends racing on one connection: the one that finds
        // `turn_in_flight` (the lock's early check or the send gate) comes back
        // `Rerouted` with a handle; with no admission it stays
        // `TurnInProgress`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_handle_send_uses_the_kept_result_while_activations_hold() {
        // Send by a rerouted handle with every activation unchanged: the kept
        // visible blocks and frames go out, `prompt_before` is not called
        // again (an appending hook does not apply twice).
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_handle_send_readmits_the_original_after_a_revocation() {
        // Revoke the extension that appended text, then send the handle: the
        // original is admitted again and the revoked activation's text never
        // goes out.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_handle_is_one_shot_and_bound_to_its_conversation() {
        // A second send of the same handle, a send for another conversation,
        // and an expired handle (`PROMPT_HANDLE_TTL`, paused clock) are
        // `PromptHandleRejected`; nothing is enqueued.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_superseded_handles_are_released_when_the_guide_is_sent() {
        // A board / assistant guidance rerouted with a handle and sent as the
        // next turn with `PromptSource::...().superseding([handle])`: the
        // handle is released (a later send of it is rejected) and the
        // guidance prompt is admitted on its own.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_pull_feedback_is_admitted_when_queued_as_feedback() {
        // A pull-channel note: `prompt_before` runs with kind `feedback`,
        // origin `user`, before `FeedbackSubmitted` is emitted; a deny emits
        // nothing and answers `Denied`.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_pull_feedback_keeps_display_wire_and_original_apart() {
        // The queued `FeedbackItem.text` is the display copy; the kept
        // admission holds the approved text plus its extension context frame
        // (handed to the agent) and the original with its activations.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_listener_rechecks_activations_before_handing_feedback() {
        // Revoke the extension between queueing and `check_user_feedback`:
        // `recheck_pending_feedback` re-admits the original; the response
        // carries the re-admitted text, the same ids in `_commit_ids`, and
        // nothing is committed on a failed write.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_feedback_resend_exchanges_the_note_for_a_prompt_handle() {
        // `exchange_feedback_handle` on an unread note: a prompt handle bound
        // to the conversation; the next turn's `UserMessage` clears the notes
        // but the kept original survives; sending the handle admits it again
        // as a prompt (kind `prompt`).
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_queued_resends_keep_their_originals_one_after_another() {
        // Two exchanged notes queued back to back: sending the first does not
        // drop the second's original; both go out with their own text.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_concurrent_sends_on_one_connection_each_admit_once() {
        // Several concurrent sends (two windows, an IM message) on one
        // connection: each runs `prompt_before` once, exactly one starts the
        // turn, the rest are rerouted with handles; nothing is double-sent.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_cancelled_caller_leaves_nothing_behind() {
        // Drop the caller's future while `prompt_before` runs (an HTTP client
        // disconnecting): no command, no row change, no kept handle.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_slow_hook_does_not_stall_the_connection() {
        // A `prompt_before` that takes 8 s on a send into a busy connection:
        // the running turn's `session/update`s keep being applied and
        // emitted, a permission answer and a cancel go through meanwhile; the
        // hook never runs on the connection loop.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_edited_resend_is_admitted_before_the_rewind() {
        // An edited message (rewind target): admission runs first; a deny
        // leaves the session uncut; an admitted edit is the cut session's
        // next turn, with the approved blocks.
    }

    #[test]
    #[ignore = "X2: pending"]
    fn admission_receipt_is_delivered_with_extension_frames_attached() {
        // An assistant follow-up with a receipt and an extension frame: the
        // receipt is asked before the write and told when the agent answered,
        // exactly as without the frame.
    }
}
