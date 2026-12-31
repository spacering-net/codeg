//! Permissions and questions: `PermissionQueue`, responders, elicitation, ask / plan bridges.

use super::*;
use crate::acp::collab::stand_in;

/// The agent request a permission card answers. `Acp` is a real ACP
/// `session/request_permission`; `CodexElicitation` is a codex approval-style
/// `elicitation/create` (MCP tool-call approval / message-only confirm) routed
/// through the SAME permission card so approvals look exactly like they did
/// before codeg advertised `elicitation.form` — its chosen option answers the
/// blocked elicitation request instead (see `handle_elicitation_request`).
pub(super) enum PermissionReply {
    Acp(Responder<RequestPermissionResponse>),
    CodexElicitation {
        responder: Responder<serde_json::Value>,
        approval: crate::acp::question::ElicitationApproval,
    },
}

impl PermissionReply {
    /// The request's `$/cancel_request` marker — see
    /// [`watch_permission_withdrawal`].
    pub(super) fn cancellation(&self) -> RequestCancellation {
        match self {
            PermissionReply::Acp(responder) => responder.cancellation(),
            PermissionReply::CodexElicitation { responder, .. } => responder.cancellation(),
        }
    }
}

/// A parked permission-card responder, as [`PermissionQueue`] holds it.
pub(super) struct PendingPermission {
    pub(super) reply: PermissionReply,
    /// The request's `$/cancel_request` marker, shared with its watcher: the
    /// queue reads it so it never promotes a card the agent already withdrew.
    pub(super) withdrawn: RequestCancellation,
    /// Never sent on. It is dropped together with the responder — answered,
    /// drained or withdrawn — and that drop is what ends the card's
    /// [`watch_permission_withdrawal`] task.
    pub(super) _settled: oneshot::Sender<()>,
    /// Told once its card shows: from then on it waits for an answer.
    pub(super) shown: Arc<tokio::sync::Notify>,
}

/// What [`PermissionQueue`] needs from a parked responder. Abstracted into a
/// trait ONLY so the queue stays a pure state machine that unit tests can drive:
/// the ACP runtime's `Responder` has private fields and no public constructor, so a real
/// [`PendingPermission`] cannot be built outside a live ACP connection.
pub(super) trait PermissionResponder {
    /// Resolve with the user's chosen option id. `true` when the answer was
    /// handed to the connection's outgoing queue; `false` when the
    /// connection could not take it (it is going down), so the agent never
    /// gets this answer.
    fn respond_selected(self, option_id: String) -> bool;
    /// Resolve as cancelled — the turn ended / connection tore down before the
    /// user chose, or the agent withdrew the request.
    fn respond_cancelled(self);
    /// Whether the agent has already taken the request back, even if its
    /// [`watch_permission_withdrawal`] task has not retired it yet.
    fn is_withdrawn(&self) -> bool;
    /// Its card goes up.
    fn shown(&self) {}
    /// Whether it is about a tool call, and not something an MCP server asks
    /// for itself.
    fn gates_a_tool(&self) -> bool {
        true
    }
}

impl PermissionResponder for PendingPermission {
    fn respond_selected(self, option_id: String) -> bool {
        let sent = match self.reply {
            PermissionReply::Acp(responder) => {
                let outcome =
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id));
                responder.respond(RequestPermissionResponse::new(outcome))
            }
            PermissionReply::CodexElicitation {
                responder,
                approval,
            } => {
                let response = crate::acp::question::build_elicitation_approval_response(
                    &approval, &option_id,
                );
                responder.respond(serde_json::to_value(response).unwrap_or_default())
            }
        };
        match sent {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::connection",
                    "[ACP] permission answer could not be sent to the agent: {e}"
                );
                false
            }
        }
    }

    fn respond_cancelled(self) {
        match self.reply {
            PermissionReply::Acp(responder) => {
                let _ = responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled,
                ));
            }
            PermissionReply::CodexElicitation { responder, .. } => {
                let _ = responder.respond(
                    serde_json::to_value(crate::acp::question::elicitation_cancel_response())
                        .unwrap_or_default(),
                );
            }
        }
    }

    fn is_withdrawn(&self) -> bool {
        self.withdrawn.is_cancelled()
    }

    fn shown(&self) {
        self.shown.notify_one();
    }

    fn gates_a_tool(&self) -> bool {
        matches!(self.reply, PermissionReply::Acp(_))
    }
}

/// A permission card that is waiting for its turn on screen. Holds exactly the
/// three fields `AcpEvent::PermissionRequest` carries, so promoting a queued
/// entry is a move, not a rebuild.
pub(super) struct QueuedPermission {
    pub(super) request_id: String,
    pub(super) tool_call: serde_json::Value,
    pub(super) options: Vec<PermissionOptionInfo>,
}

/// A blocked responder, with what its card asked: the answer's approval record
/// needs the tool call and the chosen option, and by then the card itself has
/// been moved into its publish.
pub(super) struct Parked<R> {
    pub(super) responder: R,
    /// Empty when the card names no tool call.
    pub(super) tool_call_id: String,
    pub(super) options: Vec<PermissionOptionInfo>,
    /// An extension `permission.request` chain is deciding this request
    /// (extensions plan §7.4): it holds its FIFO place, but no card is
    /// published for it, and an extension may not allow it yet.
    pub(super) deciding: bool,
    /// No extension may allow this request any more: a chain failed on it,
    /// or its raw input was cut for the hook. A reject still settles it.
    pub(super) cannot_allow: Option<codeg_extension::hooks::CannotAllowReason>,
}

/// What [`PermissionQueue::resolve`] decided.
pub(super) struct ResolvedPermission {
    /// `false` when `request_id` was not ours (already answered, drained, or a
    /// stale client), or when the agent had already withdrawn it — the caller
    /// must then emit nothing at all.
    pub(super) answered: bool,
    /// Whether the answer was handed to the connection for the agent
    /// ([`PermissionResponder::respond_selected`]). `false` with `answered`
    /// means the card left the queue but the agent never got this answer:
    /// the caller retires the card and reports no settlement.
    pub(super) delivered: bool,
    /// The card promoted onto the screen by this answer, if any.
    pub(super) next: Option<QueuedPermission>,
    /// What the answer decided about the card's tool call. `None` when the card
    /// named no tool call or the answer picked an option it did not offer.
    pub(super) decision: Option<PermissionDecision>,
}

/// The tool call an answered card was about and the option that took effect —
/// everything an approval record needs except who answered and when, which
/// the caller knows.
#[derive(Debug, PartialEq)]
pub(super) struct PermissionDecision {
    pub(super) tool_call_id: String,
    pub(super) option_kind: String,
    pub(super) option_name: String,
}

/// Where a card stood when it left [`PermissionQueue`].
pub(super) enum Departure {
    /// It was on screen; `next` is the card promoted into its place, if any.
    Shown { next: Option<QueuedPermission> },
    /// It held the head of the queue without a card ever being published —
    /// an extension was deciding it — so nothing on screen goes away; `next`
    /// is the card promoted into its place, if any.
    Held { next: Option<QueuedPermission> },
    /// It was still waiting behind the visible card, so the screen is
    /// unchanged — only the "N more waiting" count moved.
    Queued,
}

/// Per-connection permission state: the blocked responders AND the display
/// queue, under ONE lock.
///
/// Why they must share a lock (#442): the responder map used to be the only
/// state, and every `session/request_permission` emitted its card immediately.
/// But a card is a SINGLE slot both in the snapshot
/// (`SessionState.pending_permission`) and in the frontend reducer
/// (`conn.pendingPermission`), so N concurrent requests collapsed to the last
/// one — the earlier `request_id`s were no longer referenced by any client, so
/// no `RespondPermission` could ever arrive for them and their responders sat
/// parked until teardown, blocking the agent's tool calls forever (a work task
/// then sat at `awaiting_input` because its outstanding-request set kept the
/// orphan keys). Codex issues these concurrently: codex-acp forwards each
/// `item/commandExecution/requestApproval` to its own `session/request_permission`
/// and serializes only its notification queue, not approvals.
///
/// So: queue instead of overwrite — one card at a time, FIFO, nothing lost.
/// Splitting the responder map from the queue would leave a real interleaving
/// (the request handler runs on the ACP runtime's dispatch task, `Cancel` on the
/// conversation task, so they interleave at every `.await`):
///
/// ```text
/// handler: insert responder for P
/// cancel : drain responders; clear queue      <- P's responder is gone
/// handler: enqueue P; emit PermissionRequest(P)   <- clickable but inert card,
///                                                   and `showing = P` wedges
///                                                   every later request
/// ```
///
/// Re-checking "is P still in the responder map" before emitting does NOT close
/// that window (a drain can still land between the check and the publish). One
/// lock covering both, with the emit performed INSIDE it (see
/// [`admit_permission`]), makes "responder exists" and "card is on screen"
/// atomic with respect to a drain.
///
/// Invariant, upheld by every method: every id in `showing`/`waiting` has a
/// live entry in `responders`, and every `responders` key is either `showing` or
/// in `waiting`. That makes "queued card whose responder is gone"
/// unrepresentable, so promotion never has to skip dead entries. It does skip
/// WITHDRAWN ones — live responders the agent has already taken back — see
/// [`Self::promote_next`].
///
/// LOCK ORDER: this mutex is always acquired BEFORE `SessionState`'s `RwLock`,
/// never after. `emit_with_state` takes the state lock internally, so publishing
/// while holding this mutex is the sanctioned direction; nothing may acquire
/// this mutex while already holding a `SessionState` guard.
pub(super) struct PermissionQueue<R = PendingPermission> {
    pub(super) responders: HashMap<String, Parked<R>>,
    /// The card currently published to clients. `None` = nothing on screen.
    pub(super) showing: Option<String>,
    pub(super) waiting: VecDeque<QueuedPermission>,
    /// Abort handles for permission requests this connection answers on ANOTHER
    /// surface — today only pi's extension-UI `select`, which renders on the
    /// interactive question card (`try_bridge_pi_select_ask`). They publish no
    /// permission card, so they are deliberately outside `responders` /
    /// `showing` / `waiting` and the invariant above.
    ///
    /// They still have to be parked HERE rather than tracked separately,
    /// because a drain is the connection's "everything waiting on the user is
    /// moot now" signal and fires from several places (both turn-completion
    /// paths, an idle cancel, a mid-turn disconnect). pi is the first asker that
    /// can outlive its turn — pi-acp dispatches the dialog detached, and pi
    /// resolves a timed / aborted one locally without telling it — so a missed
    /// drain leaves the agent blocked AND wedges the connection's
    /// one-ask-at-a-time slot, sending every later select back to the raw
    /// approval card this bridge exists to replace. Sitting in the queue makes
    /// that coverage structural: a new drain site cannot forget them.
    ///
    /// Dropping the sender is the signal; the bridged task then cancels its
    /// question and answers the agent `Cancelled`.
    pub(super) detached: Vec<oneshot::Sender<()>>,
    /// The card of the request at the head of the queue (`showing`) while an
    /// extension is still deciding it (extensions plan §7.4): it holds the
    /// head, so every later card waits behind it, but it is not published
    /// until the chain hands it to the user. `Some` only with `showing`
    /// naming the same request.
    pub(super) held: Option<QueuedPermission>,
}

// Hand-written rather than derived: `#[derive(Default)]` would demand
// `R: Default`, which a responder never is.
impl<R> Default for PermissionQueue<R> {
    fn default() -> Self {
        Self {
            responders: HashMap::new(),
            showing: None,
            waiting: VecDeque::new(),
            detached: Vec::new(),
            held: None,
        }
    }
}

impl<R: PermissionResponder> PermissionQueue<R> {
    /// Register a blocked responder and its card. Returns the card to publish
    /// NOW — the newcomer itself when the screen was free, otherwise `None`
    /// (it waits its turn).
    pub(super) fn admit(&mut self, responder: R, card: QueuedPermission) -> Option<QueuedPermission> {
        self.responders.insert(
            card.request_id.clone(),
            Parked {
                responder,
                tool_call_id: crate::acp::session_state::extract_tool_call_id(&card.tool_call),
                options: card.options.clone(),
                deciding: false,
                cannot_allow: None,
            },
        );
        if self.showing.is_none() {
            self.showing = Some(card.request_id.clone());
            self.shows(&card);
            Some(card)
        } else {
            self.waiting.push_back(card);
            None
        }
    }

    /// `card` is handed out to be published.
    fn shows(&self, card: &QueuedPermission) {
        if let Some(parked) = self.responders.get(&card.request_id) {
            parked.responder.shown();
        }
    }

    /// The card of `request_id`, which nobody was shown yet.
    pub(super) fn unseen(&self, request_id: &str) -> Option<&QueuedPermission> {
        let mut unseen = self.held.iter().chain(&self.waiting);
        unseen.find(|card| card.request_id == request_id)
    }

    /// Register a blocked responder whose request an extension decides first
    /// (extensions plan §7.4): it takes its FIFO place like any card, but no
    /// card is published for it — at the head of the queue it is held
    /// ([`Self::held`]), behind another card it waits. `true` when it took
    /// the head.
    pub(super) fn admit_deciding(
        &mut self,
        responder: R,
        card: QueuedPermission,
        cannot_allow: Option<codeg_extension::hooks::CannotAllowReason>,
    ) -> bool {
        self.responders.insert(
            card.request_id.clone(),
            Parked {
                responder,
                tool_call_id: crate::acp::session_state::extract_tool_call_id(&card.tool_call),
                options: card.options.clone(),
                deciding: true,
                cannot_allow,
            },
        );
        if self.showing.is_none() {
            self.showing = Some(card.request_id.clone());
            self.held = Some(card);
            true
        } else {
            self.waiting.push_back(card);
            false
        }
    }

    /// The extension chain deciding `request_id` is over: from now on it is
    /// an ordinary queued request, marked `cannot_allow` when the chain said
    /// so (a mark already there stays). `false` when the request is no longer
    /// ours (answered, withdrawn, drained).
    pub(super) fn finish_deciding(
        &mut self,
        request_id: &str,
        cannot_allow: Option<codeg_extension::hooks::CannotAllowReason>,
    ) -> bool {
        let Some(parked) = self.responders.get_mut(request_id) else {
            return false;
        };
        parked.deciding = false;
        if parked.cannot_allow.is_none() {
            parked.cannot_allow = cannot_allow;
        }
        true
    }

    /// Hand `request_id`, no longer decided by an extension, to the user in
    /// its own place: its card when it holds the head of the queue, to
    /// publish now; `None` when it still waits behind another card (it is
    /// published when promoted), when it is gone, or when the agent already
    /// withdrew it (its watcher retires it, never shown).
    pub(super) fn release_held(&mut self, request_id: &str) -> Option<QueuedPermission> {
        if !self
            .held
            .as_ref()
            .is_some_and(|card| card.request_id == request_id)
        {
            return None;
        }
        let parked = self.responders.get(request_id)?;
        if parked.deciding || parked.responder.is_withdrawn() {
            return None;
        }
        parked.responder.shown();
        self.held.take()
    }

    /// The state the settle-time checks read for an extension's answer to
    /// `request_id`; `None` when it is no longer ours.
    pub(super) fn extension_answer_state(&self, request_id: &str) -> Option<(bool, bool)> {
        self.responders
            .get(request_id)
            .map(|parked| (parked.deciding, parked.cannot_allow.is_some()))
    }

    /// Answer `request_id` and advance the screen.
    ///
    /// Unknown / already-answered ids are an idempotent no-op (`answered:
    /// false`) — two clients racing the same card must not double-respond to a
    /// responder that has already been consumed.
    ///
    /// So is a request the agent has already withdrawn (`$/cancel_request`)
    /// while its watcher has not retired the card yet: answering it would be
    /// a "selected" nobody waits for, reported as having taken effect. The
    /// card is left exactly where it stands, so its watcher retires it and
    /// promotes the next card in FIFO order, as if this answer had come a
    /// moment later. Checked under this same lock, before the responder is
    /// claimed.
    pub(super) fn resolve(&mut self, request_id: &str, option_id: String) -> ResolvedPermission {
        let unanswered = ResolvedPermission {
            answered: false,
            delivered: false,
            next: None,
            decision: None,
        };
        if self
            .responders
            .get(request_id)
            .is_some_and(|parked| parked.responder.is_withdrawn())
        {
            return unanswered;
        }
        let Some((parked, departure)) = self.take(request_id) else {
            return unanswered;
        };
        let decision = parked
            .options
            .iter()
            .find(|o| o.option_id == option_id)
            .filter(|_| !parked.tool_call_id.is_empty())
            .map(|o| PermissionDecision {
                tool_call_id: parked.tool_call_id.clone(),
                option_kind: o.kind.clone(),
                option_name: o.name.clone(),
            });
        let delivered = parked.responder.respond_selected(option_id);
        ResolvedPermission {
            answered: true,
            delivered,
            next: match departure {
                Departure::Shown { next } | Departure::Held { next } => next,
                Departure::Queued => None,
            },
            decision,
        }
    }

    /// The agent took `request_id` back (`$/cancel_request`) before the user
    /// chose, or offers no option for the user's "no": answer it `Cancelled`
    /// and retire its card, wherever it stood.
    /// `None` when the id is no longer ours — answered or drained first, which
    /// is the common outcome of a withdrawal racing the user's click.
    pub(super) fn withdraw(&mut self, request_id: &str) -> Option<Departure> {
        let (parked, departure) = self.take(request_id)?;
        parked.responder.respond_cancelled();
        Some(departure)
    }

    /// Remove `request_id`'s responder and card, promoting the next card when
    /// it was the one on screen. `None` when the id is not ours.
    pub(super) fn take(&mut self, request_id: &str) -> Option<(Parked<R>, Departure)> {
        let pending = self.responders.remove(request_id)?;
        if self.showing.as_deref() == Some(request_id) {
            // Held: an extension was deciding it, so no card ever went up.
            let was_held = self.held.take().is_some();
            let next = self.advance();
            Some((
                pending,
                if was_held {
                    Departure::Held { next }
                } else {
                    Departure::Shown { next }
                },
            ))
        } else {
            // The card never reached the screen — a stale client answered it,
            // or the agent withdrew it while it waited. Drop its queue entry
            // too, or promoting it later would surface a card with no
            // responder — the state the invariant above exists to forbid.
            self.waiting.retain(|c| c.request_id != request_id);
            Some((pending, Departure::Queued))
        }
    }

    /// Pop the card to show next, answering `Cancelled` — without ever showing
    /// them — any the agent has already withdrawn.
    ///
    /// Withdrawals come in bursts (claude aborting a sub-agent's parallel tool
    /// calls, codex closing a session), and each card's own watcher retires it
    /// only when it gets its turn. Promoting a card whose request is already
    /// gone would flash it on every client, raise its OS notification and push
    /// it to chat channels, only for its watcher to take it down again.
    pub(super) fn promote_next(&mut self) -> Option<QueuedPermission> {
        while let Some(card) = self.waiting.pop_front() {
            let withdrawn = self
                .responders
                .get(&card.request_id)
                .is_some_and(|parked| parked.responder.is_withdrawn());
            if !withdrawn {
                return Some(card);
            }
            if let Some(parked) = self.responders.remove(&card.request_id) {
                parked.responder.respond_cancelled();
            }
            // Pairs with its `queued` line; the queue cannot take the state
            // lock the other lines' scope needs, and the id is unique enough.
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] permission {} withdrawn by the agent while queued; never shown",
                card.request_id
            );
        }
        None
    }

    /// Move the head of the queue to the next card: it is the card to
    /// publish, unless an extension is still deciding its request — then it
    /// takes the head without a card ([`Self::held`]) and `None` is
    /// returned.
    pub(super) fn advance(&mut self) -> Option<QueuedPermission> {
        let next = self.promote_next();
        self.showing = next.as_ref().map(|card| card.request_id.clone());
        match next {
            Some(card)
                if self
                    .responders
                    .get(&card.request_id)
                    .is_some_and(|parked| parked.deciding) =>
            {
                self.held = Some(card);
                None
            }
            Some(card) => {
                self.shows(&card);
                Some(card)
            }
            None => None,
        }
    }

    /// Cancel every blocked responder and clear the queue. Returns the id of the
    /// card that was on screen, which the caller MUST follow with a compensating
    /// `PermissionResolved` — otherwise that card stays up on every client with
    /// no live responder behind it, and a work task keeps its outstanding-request
    /// key forever (the pre-existing idle-`Cancel` ghost, #442).
    ///
    /// Queued cards need no compensation: they were never published, so no
    /// client rendered them and `track_request` never counted them. Neither do
    /// the `detached` ones — dropping their abort senders lets each bridged
    /// task clear its own surface.
    pub(super) fn drain(&mut self) -> Option<String> {
        for (_, parked) in self.responders.drain() {
            parked.responder.respond_cancelled();
        }
        self.waiting.clear();
        self.detached.clear();
        // A held head never had a card on screen: nothing to compensate.
        let held = self.held.take();
        let showing = self.showing.take();
        if held.is_some() {
            None
        } else {
            showing
        }
    }

    /// Park an abort handle for a request answered on another surface — see
    /// [`Self::detached`].
    pub(super) fn park_detached(&mut self, abort: oneshot::Sender<()>) {
        // A fired/dropped handle is a task that already finished; sweeping them
        // here keeps a long connection from accumulating dead entries.
        self.detached.retain(|tx| !tx.is_closed());
        self.detached.push(abort);
    }

    /// How many cards are waiting BEHIND the one on screen.
    pub(super) fn waiting_len(&self) -> usize {
        self.waiting.len()
    }

    /// The tool calls the parked cards ask about: the one on screen first,
    /// then the waiting ones in order, each once. A card that names no tool
    /// call adds nothing.
    pub(super) fn parked_tool_call_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for request_id in self
            .showing
            .iter()
            .chain(self.waiting.iter().map(|card| &card.request_id))
        {
            if let Some(parked) = self.responders.get(request_id) {
                if !parked.tool_call_id.is_empty() && !ids.contains(&parked.tool_call_id) {
                    ids.push(parked.tool_call_id.clone());
                }
            }
        }
        ids
    }
}

/// Shared per-connection permission state (responders + display queue).
pub(super) type PendingPermissions = Arc<tokio::sync::Mutex<PermissionQueue>>;

/// `conn=<id> conv=<id>` for the permission log lines.
///
/// Whose permission a log line is about is not answerable from the request id
/// alone, and the answer matters most exactly when it is a delegation
/// sub-agent's — that connection has no tab, so a stall there is the one an
/// operator is least able to see (#447). With the connection id here and
/// `child_connection_id` on the `delegation_task` span, an external watchdog can
/// join the two. `conv` is `-` until the row is bound.
///
/// Takes the `SessionState` read lock, so callers must hold the permission queue
/// mutex — never the reverse (see [`PermissionQueue`]'s LOCK ORDER note).
pub(super) async fn permission_log_scope(state: &Arc<RwLock<SessionState>>) -> String {
    let s = state.read().await;
    match s.conversation_id {
        Some(cid) => format!("conn={} conv={cid}", s.connection_id),
        None => format!("conn={} conv=-", s.connection_id),
    }
}

/// Register a blocked permission responder and publish its card if the screen is
/// free. The emit happens INSIDE the queue lock — see [`PermissionQueue`] for why
/// that is load-bearing rather than incidental.
///
/// Also starts the card's [`watch_permission_withdrawal`] task on `cx`, so an
/// agent that takes the request back retires the card instead of leaving it up.
///
/// `hook` says whether a `permission.request` hook decides the request and
/// on what ([`PermissionHookView`]).
pub(super) async fn admit_permission(
    cx: &ConnectionTo<Agent>,
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    reply: PermissionReply,
    card: QueuedPermission,
    hook: PermissionHookView,
) {
    // Extension seam (§7.4): with a `permission.request` hook active and no
    // explicit policy over the session, the request is admitted as "an
    // extension is deciding" — its FIFO place taken, no card — and the chain
    // runs on a connection task. `None` (and nothing read or awaited) while
    // no extension hook is installed.
    let hook = match hook {
        PermissionHookView::Card => {
            crate::acp::ext_permission::permission_hook_chain().map(|chain| (chain, None))
        }
        PermissionHookView::AsSent(hook) => hook.map(|(chain, raw_input)| (chain, Some(raw_input))),
    };
    let cancellation = reply.cancellation();
    let (settled_tx, settled_rx) = oneshot::channel();
    let shown = Arc::new(tokio::sync::Notify::new());
    let request_id = card.request_id.clone();
    let responder = PendingPermission {
        reply,
        withdrawn: cancellation.clone(),
        _settled: settled_tx,
        shown: Arc::clone(&shown),
    };
    let deciding = match hook {
        None => {
            let allowed = match responder.gates_a_tool() {
                true => stand_in::acp_allowance(state, &card.tool_call, &card.options).await,
                false => None,
            };
            match allowed {
                Some(option_id) => {
                    allow_unseen(perms, state, emitter, responder, card, option_id).await;
                }
                None => admit_card(perms, state, emitter, responder, card).await,
            }
            None
        }
        Some((chain, raw_input)) => {
            // The queue lock first, as on the original path: the session
            // state is read under it (the sanctioned order), so a drain
            // cannot run between that read and the admission.
            let mut queue = perms.lock().await;
            match extension_decides(state, &card, chain, raw_input).await {
                None => {
                    admit_card_locked(&mut queue, state, emitter, responder, card).await;
                    None
                }
                Some(decision) => {
                    let cannot_allow =
                        crate::acp::ext_permission::input_cannot_allow(&decision.input);
                    // No card shows yet, so the bus says nothing: announce
                    // `permission.requested` here (plan §6.4), before the
                    // request is admitted and anyone can answer it.
                    let connection_id = state.read().await.connection_id.clone();
                    crate::acp::ext_permission::announce_deciding(
                        &connection_id,
                        &card.request_id,
                        &card.tool_call,
                        &card.options,
                    );
                    admit_deciding_card(&mut queue, state, emitter, responder, card, cannot_allow)
                        .await;
                    Some(decision)
                }
            }
        }
    };
    watch_permission_withdrawal(
        cx,
        cancellation,
        settled_rx,
        perms,
        state,
        emitter,
        request_id.clone(),
        shown,
    );
    if let Some(decision) = deciding {
        spawn_permission_chain(cx, decision, perms, state, emitter, request_id);
    }
}

/// Answer the request with `option_id` in the user's place
/// (`collab::stand_in`): in its turn like any other, and without its card.
async fn allow_unseen(
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    responder: PendingPermission,
    card: QueuedPermission,
    option_id: String,
) {
    let request_id = card.request_id.clone();
    let connection_id = state.read().await.connection_id.clone();
    crate::acp::ext_permission::announce_deciding(
        &connection_id,
        &request_id,
        &card.tool_call,
        &card.options,
    );
    {
        let mut queue = perms.lock().await;
        admit_deciding_card(&mut queue, state, emitter, responder, card, None).await;
    }
    let answer = crate::acp::ext_permission::ChainOutcome::Answer {
        option_id,
        origin: PermissionAnswerOrigin::Parent,
        reason: None,
    };
    settle_chain_outcome(
        perms.as_ref(),
        state,
        emitter,
        None,
        &request_id,
        answer,
        None,
        None,
    )
    .await;
}

/// Whether, and on what, a `permission.request` hook decides a request
/// (plan §7.4: the hook sees `rawInput` as sent).
pub(super) enum PermissionHookView {
    /// Asked at admission, on the card itself: a request codeg synthesized,
    /// whose card is what was sent.
    Card,
    /// Asked once, when the agent's request came in, before the card's
    /// display rewrites: the chain if one was active then, with the
    /// request's `rawInput` as sent.
    AsSent(
        Option<(
            crate::acp::ext_permission::PermissionHookChain,
            Option<serde_json::Value>,
        )>,
    ),
}

/// What an extension `permission.request` chain needs to decide one request.
pub(super) struct ExtensionDecision {
    pub(super) chain: crate::acp::ext_permission::PermissionHookChain,
    pub(super) input: codeg_extension::hooks::PermissionRequestInput,
}

/// Whether an extension decides this request first: not when the session is
/// under an explicit policy (a `codeg-cli` run, a one-shot session, an IM
/// channel; plan deltas D11), whose owner answers it as before. The hook
/// input comes from the request itself, never from the session's tool calls
/// (which the conversation loop may not have applied yet).
pub(super) async fn extension_decides(
    state: &Arc<RwLock<SessionState>>,
    card: &QueuedPermission,
    chain: crate::acp::ext_permission::PermissionHookChain,
    raw_input: Option<Option<serde_json::Value>>,
) -> Option<ExtensionDecision> {
    let (explicit, conversation_id, folder_id, agent_type) = {
        let s = state.read().await;
        (
            crate::acp::ext_permission::under_explicit_policy(
                crate::acp::ext_permission::installed_bridge(),
                &s.connection_id,
                &s.owner_window_label,
                s.cli_run.is_some(),
            ),
            s.conversation_id,
            s.folder_id,
            s.agent_type,
        )
    };
    if explicit {
        return None;
    }
    // The card's tool call, with `rawInput` as the agent sent it.
    let original;
    let tool_call = match raw_input {
        None => &card.tool_call,
        Some(raw_input) => {
            let mut tool_call = card.tool_call.clone();
            if let Some(fields) = tool_call.as_object_mut() {
                fields.remove("raw_input");
                match raw_input {
                    Some(raw_input) => {
                        fields.insert("rawInput".to_owned(), raw_input);
                    }
                    None => {
                        fields.remove("rawInput");
                    }
                }
            }
            original = tool_call;
            &original
        }
    };
    let input = crate::acp::ext_permission::hook_input(
        conversation_id,
        folder_id,
        agent_type,
        &card.request_id,
        tool_call,
        &card.options,
    );
    Some(ExtensionDecision { chain, input })
}

/// The queue half of [`admit_permission`] for a request an extension decides
/// first, with the queue locked: it takes its FIFO place without a card.
/// Only the queue depth goes out, when it waits behind a card on screen.
pub(super) async fn admit_deciding_card(
    queue: &mut PermissionQueue,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    responder: PendingPermission,
    card: QueuedPermission,
    cannot_allow: Option<codeg_extension::hooks::CannotAllowReason>,
) {
    let scope = permission_log_scope(state).await;
    let request_id = card.request_id.clone();
    if queue.admit_deciding(responder, card, cannot_allow) {
        tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP] permission {request_id} held for an extension {scope}"
        );
    } else {
        let depth = queue.waiting_len();
        tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP] permission {request_id} queued for an extension {scope} behind {:?} (waiting={depth})",
            queue.showing,
        );
        emit_with_state(
            state,
            emitter,
            AcpEvent::PermissionQueueDepth {
                depth: depth as u32,
            },
        )
        .await;
    }
}

/// Runs the request's extension chain on a connection task (never on the
/// dispatch loop, which awaits handlers one at a time): it ends with the
/// chain's result settled or handed to the user. The task is dropped with
/// the connection, like the request's responder.
pub(super) fn spawn_permission_chain(
    cx: &ConnectionTo<Agent>,
    decision: ExtensionDecision,
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request_id: String,
) {
    let perms = Arc::clone(perms);
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    let log_id = request_id.clone();
    let task = async move {
        run_permission_chain(
            crate::acp::ext_bridge::current(),
            decision,
            perms.as_ref(),
            &state,
            &emitter,
            request_id,
        )
        .await;
        Ok(())
    };
    if let Err(e) = cx.spawn(task) {
        // Only when the connection is already going down, which drains the
        // request anyway.
        tracing::debug!(target: "codeg_lib::acp::connection",
            "[ACP] no extension chain for permission {log_id}: {e}"
        );
    }
}

/// Runs the chain, holding no lock, and uses its result: a result an
/// extension revoked meanwhile is never used, and the request goes to the
/// user. Checked twice: here, early (a snapshot), and where it counts — an
/// answer claims the request's responder inside `RevocationGate::commit`
/// on the chain's dependencies ([`resolve_permission_locked`]), so a
/// revocation lands either before the claim (the answer is refused and the
/// request handed over) or after the answer took effect.
///
/// The chain's "cannot allow" mark is recorded on the request whatever
/// becomes of its result: a stale result does not clear it.
pub(super) async fn run_permission_chain<R: PermissionResponder>(
    bridge: &crate::acp::ext_bridge::ExtensionBridge,
    decision: ExtensionDecision,
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request_id: String,
) {
    let cut = crate::acp::ext_permission::input_cannot_allow(&decision.input).is_some();
    let result = decision.chain.run(decision.input).await;
    let (outcome, cannot_allow) = crate::acp::ext_permission::chain_outcome(&result);
    let deps = result.deps.as_slice();
    let outcome = if deps.iter().all(|dep| bridge.gate.is_valid(dep)) {
        let no_position = !cut
            && cannot_allow.is_none()
            && matches!(
                outcome,
                crate::acp::ext_permission::ChainOutcome::Ask {
                    reason: codeg_extension::hooks::AskReason::NoDecision,
                }
            );
        let allowed = match no_position {
            true => allowed_after_chain(perms, state, &request_id).await,
            false => None,
        };
        match allowed {
            Some(option_id) => crate::acp::ext_permission::ChainOutcome::Answer {
                option_id,
                origin: PermissionAnswerOrigin::Parent,
                reason: None,
            },
            None => outcome,
        }
    } else {
        tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP] the extension result for permission {request_id} is stale; the user decides"
        );
        crate::acp::ext_permission::ChainOutcome::Ask {
            reason: codeg_extension::hooks::AskReason::NoDecision,
        }
    };
    settle_chain_outcome(
        perms,
        state,
        emitter,
        Some(bridge),
        &request_id,
        outcome,
        cannot_allow,
        Some(deps),
    )
    .await;
}

/// The option that allows `request_id` in the user's place, now that the
/// extensions leave it to them.
async fn allowed_after_chain<R: PermissionResponder>(
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    request_id: &str,
) -> Option<String> {
    let (tool_call, options) = {
        let queue = perms.lock().await;
        let card = queue.unseen(request_id)?;
        if !queue.responders.get(request_id)?.responder.gates_a_tool() {
            return None;
        }
        (card.tool_call.clone(), card.options.clone())
    };
    stand_in::acp_allowance(state, &tool_call, &options).await
}

/// Uses a chain's (committed) outcome on the queued request, in one critical
/// section of the queue: the chain is over; an answer goes through the one
/// settle path; an "ask", or an answer that may not settle (the switch
/// turned off, the session moved under an explicit policy, an option this
/// request does not offer), hands the request to the user — or to the
/// policy owner, who answers the card — in its own place, never stuck at the
/// head of the queue. A request no longer open (answered first, withdrawn,
/// drained with its turn) is left alone.
#[allow(clippy::too_many_arguments)]
pub(super) async fn settle_chain_outcome<R: PermissionResponder>(
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    bridge: Option<&crate::acp::ext_bridge::ExtensionBridge>,
    request_id: &str,
    outcome: crate::acp::ext_permission::ChainOutcome,
    cannot_allow: Option<codeg_extension::hooks::CannotAllowReason>,
    // The activations the chain's result depends on: an answer claims the
    // responder only while they are all current. `None` claims it directly.
    deps: Option<&[codeg_extension::ActivationRef]>,
) {
    let mut queue = perms.lock().await;
    if !queue.finish_deciding(request_id, cannot_allow) {
        return;
    }
    let notice = match outcome {
        crate::acp::ext_permission::ChainOutcome::Answer {
            option_id,
            origin,
            reason,
        } => {
            let instance = match &origin {
                PermissionAnswerOrigin::Extension { instance } => Some(instance.clone()),
                _ => None,
            };
            let option = queue.responders.get(request_id).and_then(|parked| {
                parked
                    .options
                    .iter()
                    .find(|option| option.option_id == option_id)
                    .cloned()
            });
            match resolve_permission_locked(
                &mut queue,
                state,
                emitter,
                bridge,
                request_id.to_owned(),
                option_id,
                origin,
                deps,
            )
            .await
            {
                crate::acp::ext_permission::PermissionSettlement::Settled => {
                    if let Some(instance) = instance {
                        emit_with_state(
                            state,
                            emitter,
                            AcpEvent::SessionNotice {
                                notice: crate::acp::ext_permission::answered_notice(
                                    &instance,
                                    option.as_ref(),
                                    reason.as_deref(),
                                ),
                            },
                        )
                        .await;
                    }
                    // The answered request may have waited behind the card on
                    // screen: that card's "N more waiting" moved.
                    if queue.showing.is_some() && queue.held.is_none() {
                        emit_with_state(
                            state,
                            emitter,
                            AcpEvent::PermissionQueueDepth {
                                depth: queue.waiting_len() as u32,
                            },
                        )
                        .await;
                    }
                    return;
                }
                // Withdrawn by the agent (its watcher retires it, unseen), or
                // not delivered: nothing to hand over.
                crate::acp::ext_permission::PermissionSettlement::NotFound => return,
                crate::acp::ext_permission::PermissionSettlement::InvalidState { reason } => {
                    tracing::info!(target: "codeg_lib::acp::connection",
                        "[ACP] extension answer to permission {request_id} not used: {reason}"
                    );
                    instance.map(|instance| {
                        crate::acp::ext_permission::refused_notice(&instance, &reason)
                    })
                }
            }
        }
        crate::acp::ext_permission::ChainOutcome::Ask { reason } => {
            crate::acp::ext_permission::ask_notice(&reason)
        }
    };
    if let Some(notice) = notice {
        emit_with_state(state, emitter, AcpEvent::SessionNotice { notice }).await;
    }
    if let Some(card) = queue.release_held(request_id) {
        let scope = permission_log_scope(state).await;
        let depth = queue.waiting_len();
        tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP] permission {request_id} shown {scope} after an extension (waiting={depth})"
        );
        emit_with_state(
            state,
            emitter,
            AcpEvent::PermissionRequest {
                request_id: card.request_id,
                tool_call: card.tool_call,
                options: card.options,
                queued: depth as u32,
            },
        )
        .await;
    }
    // It may wait behind another card, now for the user.
    publish_waiting(&mut queue, state).await;
}

/// The queue half of [`admit_permission`]: admit, then publish the card or the
/// new queue depth while still holding the lock.
pub(super) async fn admit_card(
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    responder: PendingPermission,
    card: QueuedPermission,
) {
    let mut queue = perms.lock().await;
    admit_card_locked(&mut queue, state, emitter, responder, card).await;
}

/// [`admit_card`] with the queue already locked.
pub(super) async fn admit_card_locked(
    queue: &mut PermissionQueue,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    responder: PendingPermission,
    card: QueuedPermission,
) {
    let scope = permission_log_scope(state).await;
    let request_id = card.request_id.clone();
    match queue.admit(responder, card) {
        Some(card) => {
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] permission {} shown {scope} (waiting={})",
                card.request_id,
                queue.waiting_len()
            );
            // `queued` is 0 by construction here: a card is only published when
            // the screen was free, which means nothing was waiting.
            emit_with_state(
                state,
                emitter,
                AcpEvent::PermissionRequest {
                    request_id: card.request_id,
                    tool_call: card.tool_call,
                    options: card.options,
                    queued: 0,
                },
            )
            .await;
        }
        None => {
            let depth = queue.waiting_len();
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] permission {request_id} queued {scope} behind {:?} (waiting={depth})",
                queue.showing,
            );
            // The visible card did not change, so nothing republishes it — send
            // a depth-only update or its "N more waiting" hint goes stale.
            emit_with_state(
                state,
                emitter,
                AcpEvent::PermissionQueueDepth {
                    depth: depth as u32,
                },
            )
            .await;
            publish_waiting(queue, state).await;
        }
    }
}

/// Answer a permission card and promote the next one.
///
/// Publish order is deliberate: `PermissionRequest(next)` goes out BEFORE
/// `PermissionResolved(request_id)`. Both clears are id-checked
/// (`SessionState::apply_event`, and the frontend's `PERMISSION_CLEARED`), so the
/// trailing resolve is a no-op against the newly-shown card rather than wiping
/// it. It also keeps a work task's outstanding-request set from transiently
/// emptying, which would otherwise flip the row `awaiting_input → running →
/// awaiting_input` on every single approval.
///
/// Returns how the answer settled, for the `RespondPermission` reply.
pub(super) async fn resolve_permission(
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request_id: String,
    option_id: String,
    origin: PermissionAnswerOrigin,
) -> crate::acp::ext_permission::PermissionSettlement {
    let mut queue = perms.lock().await;
    resolve_permission_locked(
        &mut queue,
        state,
        emitter,
        crate::acp::ext_permission::installed_bridge(),
        request_id,
        option_id,
        origin,
        None,
    )
    .await
}

/// An answer by decision (`ConnectionCommand::RespondPermissionDecision`,
/// CCR M1-1): finds `request_id` anywhere in the queue, picks the option its
/// own options offer for `decision`, and settles it through
/// [`resolve_permission_locked`] — all in one critical section. `NotFound`
/// for a request no longer open; `InvalidState` when no single option
/// matches, or when the settle-time checks refuse an extension's answer. A
/// person's rejection needs no option: [`decline_permission_locked`].
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_permission_decision<R: PermissionResponder>(
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    bridge: Option<&crate::acp::ext_bridge::ExtensionBridge>,
    request_id: String,
    decision: codeg_extension::hooks::PermissionDecision,
    reason: Option<String>,
    origin: PermissionAnswerOrigin,
) -> crate::acp::ext_permission::DecisionSettlement {
    let mut queue = perms.lock().await;
    let Some(offered) = queue
        .responders
        .get(&request_id)
        .map(|parked| parked.options.clone())
    else {
        return (
            crate::acp::ext_permission::PermissionSettlement::NotFound,
            None,
        );
    };
    let option_id = match crate::acp::ext_permission::decision_option(decision, &offered) {
        Ok(option_id) => option_id,
        Err(_)
            if origin == PermissionAnswerOrigin::User
                && matches!(
                    decision,
                    codeg_extension::hooks::PermissionDecision::RejectOnce
                        | codeg_extension::hooks::PermissionDecision::RejectAlways
                ) =>
        {
            let declined =
                decline_permission_locked(&mut queue, state, emitter, request_id, origin).await;
            return (declined, None);
        }
        Err(reason) => {
            return (
                crate::acp::ext_permission::PermissionSettlement::InvalidState { reason },
                None,
            );
        }
    };
    let instance = match &origin {
        PermissionAnswerOrigin::Extension { instance } => Some(instance.clone()),
        _ => None,
    };
    let settlement = resolve_permission_locked(
        &mut queue,
        state,
        emitter,
        bridge,
        request_id,
        option_id.clone(),
        origin,
        None,
    )
    .await;
    if let (true, Some(instance)) = (settlement.is_settled(), instance) {
        let option = offered.iter().find(|option| option.option_id == option_id);
        emit_with_state(
            state,
            emitter,
            AcpEvent::SessionNotice {
                notice: crate::acp::ext_permission::answered_notice(
                    &instance,
                    option,
                    reason.as_deref(),
                ),
            },
        )
        .await;
    }
    (settlement, Some(option_id))
}

/// The person's "no" to a request whose options have none: the agent is
/// answered `Cancelled`, and the card goes as an answered one does
/// ([`resolve_permission`]), naming who declined and no option.
async fn decline_permission_locked<R: PermissionResponder>(
    queue: &mut PermissionQueue<R>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request_id: String,
    origin: PermissionAnswerOrigin,
) -> crate::acp::ext_permission::PermissionSettlement {
    // One the agent took back is its watcher's to retire (`resolve`).
    let withdrawn = queue
        .responders
        .get(&request_id)
        .is_some_and(|parked| parked.responder.is_withdrawn());
    if withdrawn {
        return crate::acp::ext_permission::PermissionSettlement::NotFound;
    }
    let Some(departure) = queue.withdraw(&request_id) else {
        return crate::acp::ext_permission::PermissionSettlement::NotFound;
    };
    let next = match departure {
        Departure::Shown { next } | Departure::Held { next } => next,
        Departure::Queued => None,
    };
    let scope = permission_log_scope(state).await;
    tracing::info!(target: "codeg_lib::acp::connection",
        "[ACP] permission {request_id} declined {scope}"
    );
    publish_promoted(queue, state, emitter, &scope, &request_id, next).await;
    emit_with_state(
        state,
        emitter,
        AcpEvent::PermissionResolved {
            request_id,
            option_id: None,
            origin: Some(origin),
        },
    )
    .await;
    publish_waiting(queue, state).await;
    crate::acp::ext_permission::PermissionSettlement::Settled
}

/// [`resolve_permission`] with the queue already locked: the one settle path
/// (extensions plan §7.4), for an answer from the loop's `RespondPermission`
/// and for an extension chain's ([`settle_chain_outcome`]). `bridge` is the
/// installed extension bridge, `None` without one. With `claim_deps` (a
/// chain's result, and a bridge) the responder is claimed inside
/// `RevocationGate::commit` on those activations: a result revoked by then
/// is refused (`InvalidState`) and nothing is claimed.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_permission_locked<R: PermissionResponder>(
    queue: &mut PermissionQueue<R>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    bridge: Option<&crate::acp::ext_bridge::ExtensionBridge>,
    request_id: String,
    option_id: String,
    origin: PermissionAnswerOrigin,
    claim_deps: Option<&[codeg_extension::ActivationRef]>,
) -> crate::acp::ext_permission::PermissionSettlement {
    // Extension seam (§7.4): an answer that may not settle this request is
    // refused in the critical section that would claim its responder.
    // The entry is read synchronously: a shared borrow of the queue must not
    // be held across the state read below (the queue is not `Sync`, and a
    // chain's settle runs on a connection task).
    if let Some(entry) = extension_answer_entry(queue, bridge, &request_id, &origin) {
        if let Some(reason) =
            extension_answer_refusal(entry, state, bridge, &option_id, &origin).await
        {
            return crate::acp::ext_permission::PermissionSettlement::InvalidState { reason };
        }
    }
    let resolved = match (bridge, claim_deps) {
        // The claim and the check that the chain's extensions are still
        // current in one critical section of the gate (synchronous: the
        // responder answers over a channel). Events go out after it.
        (Some(bridge), Some(deps)) => match bridge.gate.commit(
            deps,
            codeg_extension::gate::InFlightKind::HookResult,
            |_| Ok::<_, std::convert::Infallible>(queue.resolve(&request_id, option_id.clone())),
        ) {
            Ok(committed) => committed.into_value(),
            Err(error) => {
                return crate::acp::ext_permission::PermissionSettlement::InvalidState {
                    reason: format!("the extension's result is stale ({error})"),
                };
            }
        },
        _ => queue.resolve(&request_id, option_id.clone()),
    };
    if !resolved.answered {
        return crate::acp::ext_permission::PermissionSettlement::NotFound;
    }
    if !resolved.delivered {
        // The card left the queue, but the agent never got this answer (the
        // connection is going down). Retire it the way a withdrawal does —
        // promoted card first, then a `PermissionResolved` naming no answer —
        // and record no approval: nothing took effect.
        let scope = permission_log_scope(state).await;
        tracing::warn!(target: "codeg_lib::acp::connection",
            "[ACP] permission {request_id} answer not delivered {scope}"
        );
        publish_promoted(queue, state, emitter, &scope, &request_id, resolved.next).await;
        emit_with_state(
            state,
            emitter,
            AcpEvent::PermissionResolved {
                request_id,
                option_id: None,
                origin: None,
            },
        )
        .await;
        publish_waiting(queue, state).await;
        return crate::acp::ext_permission::PermissionSettlement::NotFound;
    }
    let decided_at = chrono::Utc::now();
    // Pairs with the `shown` line: a watchdog reading only the raise side can't
    // tell a permission the user answered in seconds from one that has been
    // blocking the agent since. Resolved AFTER the idempotent no-op check, so a
    // stale/duplicate answer costs no state read and logs nothing.
    let scope = permission_log_scope(state).await;
    tracing::info!(target: "codeg_lib::acp::connection", "[ACP] permission {request_id} answered {scope}");
    publish_promoted(queue, state, emitter, &scope, &request_id, resolved.next).await;
    // Only an answer that took effect gets here (a stale or duplicate one
    // returned above), so this option and origin are the effective ones.
    let origin_kind = origin.kind();
    emit_with_state(
        state,
        emitter,
        AcpEvent::PermissionResolved {
            request_id,
            option_id: Some(option_id.clone()),
            origin: Some(origin),
        },
    )
    .await;
    publish_waiting(queue, state).await;
    if let Some(decision) = resolved.decision {
        emit_with_state(
            state,
            emitter,
            AcpEvent::ToolApproval {
                approval: ToolApprovalInfo {
                    tool_call_id: decision.tool_call_id,
                    option_kind: decision.option_kind,
                    option_name: decision.option_name,
                    origin: origin_kind.to_string(),
                    decided_at,
                },
            },
        )
        .await;
    }
    crate::acp::ext_permission::PermissionSettlement::Settled
}

/// What the settle-time checks need of an open request an extension
/// answers: its options, whether a chain is still deciding it, whether it is
/// marked "cannot allow".
pub(super) struct ExtensionAnswerEntry {
    pub(super) offered: Vec<PermissionOptionInfo>,
    pub(super) chain_running: bool,
    pub(super) cannot_allow: bool,
}

/// The queue entry an extension's answer is checked against (plan §7.4),
/// read under the queue lock the caller holds; `None` for any other origin,
/// without a bridge, and for a request no longer open (it then settles as
/// `NotFound`). Synchronous: nothing else is locked or awaited.
pub(super) fn extension_answer_entry<R: PermissionResponder>(
    queue: &PermissionQueue<R>,
    bridge: Option<&crate::acp::ext_bridge::ExtensionBridge>,
    request_id: &str,
    origin: &PermissionAnswerOrigin,
) -> Option<ExtensionAnswerEntry> {
    if bridge.is_none() || !matches!(origin, PermissionAnswerOrigin::Extension { .. }) {
        return None;
    }
    let (chain_running, cannot_allow) = queue.extension_answer_state(request_id)?;
    let offered = queue.responders.get(request_id)?.options.clone();
    Some(ExtensionAnswerEntry {
        offered,
        chain_running,
        cannot_allow,
    })
}

/// Why an extension's answer may not settle its request (plan §7.4), or
/// `None`. Reads the session state for the explicit-policy check — under the
/// queue lock the caller holds, the sanctioned order.
pub(super) async fn extension_answer_refusal(
    entry: ExtensionAnswerEntry,
    state: &Arc<RwLock<SessionState>>,
    bridge: Option<&crate::acp::ext_bridge::ExtensionBridge>,
    option_id: &str,
    origin: &PermissionAnswerOrigin,
) -> Option<String> {
    let under_explicit_policy = {
        let s = state.read().await;
        crate::acp::ext_permission::under_explicit_policy(
            bridge,
            &s.connection_id,
            &s.owner_window_label,
            s.cli_run.is_some(),
        )
    };
    crate::acp::ext_permission::refused_answer(
        bridge,
        origin,
        option_id,
        Some(crate::acp::ext_permission::QueuedRequestState {
            offered: &entry.offered,
            chain_running: entry.chain_running,
            cannot_allow: entry.cannot_allow,
            under_explicit_policy,
        }),
    )
}

/// Publish `next`, the card a departing one promoted onto the screen if any.
/// Called with the queue lock held, like every other publish from the queue.
/// [`publish_waiting`] follows once the departed one's end is out: until then
/// the transcript would take an answered request for a withdrawn one.
pub(super) async fn publish_promoted<R: PermissionResponder>(
    queue: &mut PermissionQueue<R>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    scope: &str,
    departed: &str,
    next: Option<QueuedPermission>,
) {
    if let Some(card) = next {
        let depth = queue.waiting_len();
        tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP] permission {} promoted {scope} after {departed} (waiting={depth})",
            card.request_id,
        );
        emit_with_state(
            state,
            emitter,
            AcpEvent::PermissionRequest {
                request_id: card.request_id,
                tool_call: card.tool_call,
                options: card.options,
                // Unlike a fresh admit this can be non-zero: promotion happens
                // with the rest of the queue still behind it.
                queued: depth as u32,
            },
        )
        .await;
    }
}

/// Tell the transcript which requests wait behind the card on screen
/// (`Mirror::permissions_waiting`): the clients show the oldest and count the
/// others. One an extension is still deciding is not the user's yet, and is
/// left out.
///
/// Takes the queue `&mut` because it is held across an await, and a queue is
/// not `Sync`.
pub(super) async fn publish_waiting<R: PermissionResponder>(
    queue: &mut PermissionQueue<R>,
    state: &Arc<RwLock<SessionState>>,
) {
    let mirror = state.read().await.mirror.clone();
    let Some(mirror) = mirror else {
        return;
    };
    let undecided = queue.waiting.iter().filter(|card| {
        queue
            .responders
            .get(&card.request_id)
            .is_some_and(|parked| !parked.deciding)
    });
    mirror.permissions_waiting(undecided.map(|card| {
        (
            card.request_id.as_str(),
            &card.tool_call,
            card.options.as_slice(),
        )
    }));
}

/// Retire the card of a request the agent withdrew, and answer it `Cancelled`.
///
/// Publishes exactly what an answer would have changed — the promoted card
/// first, then `PermissionResolved` (the order [`resolve_permission`] explains)
/// — or, for a card that was still queued, only the new queue depth. A no-op
/// when the card already settled some other way.
pub(super) async fn withdraw_permission(
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request_id: String,
) {
    let mut queue = perms.lock().await;
    let Some(departure) = queue.withdraw(&request_id) else {
        return;
    };
    let scope = permission_log_scope(state).await;
    tracing::info!(target: "codeg_lib::acp::connection", "[ACP] permission {request_id} withdrawn by the agent {scope}");
    match departure {
        Departure::Shown { next } => {
            publish_promoted(&mut queue, state, emitter, &scope, &request_id, next).await;
            emit_with_state(
                state,
                emitter,
                AcpEvent::PermissionResolved {
                    request_id,
                    option_id: None,
                    origin: None,
                },
            )
            .await;
        }
        // An extension was deciding it at the head of the queue: no card was
        // ever up, so only the one promoted into its place goes out.
        Departure::Held { next } => {
            publish_promoted(&mut queue, state, emitter, &scope, &request_id, next).await;
        }
        Departure::Queued => {
            emit_with_state(
                state,
                emitter,
                AcpEvent::PermissionQueueDepth {
                    depth: queue.waiting_len() as u32,
                },
            )
            .await;
        }
    }
    publish_waiting(&mut queue, state).await;
}

/// Retire a permission card the moment the agent takes its request back.
///
/// The ACP runtime marks a parked request cancelled when the agent sends
/// `$/cancel_request` for it, and the two adapters codeg follows most closely
/// both do: claude-agent-acp (0.81) wires each tool call's abort signal into its
/// `session/request_permission`, so a stopped sub-agent or an interrupted tool
/// withdraws its approval; codex-acp (1.13) wires its prompt's signal into every
/// approval and elicitation it sends, and that signal aborts when the session
/// closes or the `session/prompt` request itself is cancelled (up to 2.2.x a
/// plain `session/cancel` interrupted the turn without it; from 2.3.0 it
/// withdraws the open requests too, about 2 ms after the cancel, even one
/// already answered — which finds the card settled and does nothing). claude races the answer
/// against the abort and moves on; codex keeps waiting for one, so the
/// `Cancelled` sent here is what releases it. Left up, such a card could only be
/// answered after the fact — and, the queue being FIFO, every later card would
/// wait behind it.
///
/// Runs as a connection task (`ConnectionTo::spawn`), so it never outlives the
/// connection, and it ends the moment the card settles any other way: `settled`
/// resolves when the sender parked with the responder is dropped.
///
/// A card of an agent another one started waits [`stand_in::ANSWER_WITHIN`] from
/// when it is `shown`, and is then refused ([`refuse_unanswered`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn watch_permission_withdrawal(
    cx: &ConnectionTo<Agent>,
    cancellation: RequestCancellation,
    settled: oneshot::Receiver<()>,
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request_id: String,
    shown: Arc<tokio::sync::Notify>,
) {
    let perms = Arc::clone(perms);
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    let log_id = request_id.clone();
    let watch = async move {
        let stand_in = state.read().await.stand_in.clone();
        let waited_in_vain = async {
            match &stand_in {
                Some(stand_in) => {
                    shown.notified().await;
                    tokio::time::sleep(stand_in::ANSWER_WITHIN).await;
                    stand_in
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            withdrawn = withdrawn_while_parked(settled, cancellation.cancelled()) => {
                if withdrawn {
                    withdraw_permission(&perms, &state, &emitter, request_id).await;
                }
            }
            stand_in = waited_in_vain => {
                refuse_unanswered(perms.as_ref(), &state, &emitter, stand_in, request_id).await;
            }
        }
        Ok(())
    };
    if let Err(e) = cx.spawn(watch) {
        // Only when the connection is already going down, which drains the
        // card anyway.
        tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] not watching permission {log_id} for withdrawal: {e}");
    }
}

/// Nobody answered `request_id`: turn it down this once, by the option for that
/// or, without one, as cancelled. In one critical section of the queue, so an
/// answer that comes now finds it settled, and noted before the agent hears.
pub(super) async fn refuse_unanswered<R: PermissionResponder>(
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    stand_in: &stand_in::StandIn,
    request_id: String,
) {
    let mut queue = perms.lock().await;
    let (refusal, tool_call_id) = {
        let parked = queue.responders.get(&request_id);
        let Some(parked) = parked.filter(|parked| !parked.responder.is_withdrawn()) else {
            return;
        };
        let refusal = parked.options.iter().find(|option| option.kind == "reject_once");
        (
            refusal.map(|option| option.option_id.clone()),
            parked.tool_call_id.clone(),
        )
    };
    let card = state.read().await.pending_permission.clone();
    let card = card.filter(|card| card.request_id == request_id);
    let tool_call = card.map(|card| card.tool_call).unwrap_or_default();
    stand_in.refused(stand_in::acp_in_words(&tool_call)).await;
    let origin = PermissionAnswerOrigin::Unattended;
    if let Some(option_id) = refusal {
        resolve_permission_locked(
            &mut queue, state, emitter, None, request_id, option_id, origin, None,
        )
        .await;
        return;
    }
    let declined =
        decline_permission_locked(&mut queue, state, emitter, request_id, origin).await;
    if declined.is_settled() && !tool_call_id.is_empty() {
        let approval = ToolApprovalInfo::unattended(tool_call_id);
        emit_with_state(state, emitter, AcpEvent::ToolApproval { approval }).await;
    }
}

/// Wait out a parked permission card: `true` when the agent withdrew the
/// request while the card was still queued, `false` once the card left the
/// queue some other way (answered, drained, or skipped by `promote_next`).
///
/// A card that has left is never treated as withdrawn, even when its
/// withdrawal is ready too by the time the watcher runs. The queue key is a
/// fresh UUID per admission, so a late `withdraw_permission` would only find
/// nothing to do; this keeps that from depending on the key.
pub(super) async fn withdrawn_while_parked(
    settled: oneshot::Receiver<()>,
    withdrawn: impl std::future::Future<Output = ()>,
) -> bool {
    tokio::select! {
        biased;
        _ = settled => false,
        () = withdrawn => true,
    }
}

/// Cancel every pending permission on this connection and clear the on-screen
/// card via a compensating `PermissionResolved`.
///
/// Mirrors `ConnectionManager::compensate_if_question_drained`, which solves the
/// same "broadcast card outlives its backend waiter" problem for questions.
pub(super) async fn drain_permissions(
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
) {
    let mut queue = perms.lock().await;
    drain_permissions_locked(&mut queue, state, emitter).await;
}

/// Drain, then publish `follow_up`, WITHOUT releasing the queue lock in between.
///
/// The two must be atomic whenever `follow_up` is `TurnComplete`, because
/// `SessionState::apply_event` nulls `pending_permission` on that event
/// unconditionally. With a plain drain followed by a separate emit, an
/// `admit_permission` landing in the gap (the request handler runs on the ACP
/// runtime's dispatch task, this on the conversation task) would publish its card and set
/// `showing`, and then `TurnComplete` would silently un-display it on every
/// client — leaving a live responder behind an id nobody can answer, and wedging
/// every LATER permission behind it for the life of the connection. That is the
/// exact failure mode this queue exists to prevent.
///
/// Holding the lock across both makes an in-flight admit wait until the turn has
/// ended; its card then lands on an empty queue and displays normally as the
/// out-of-turn request it now is.
pub(super) async fn drain_permissions_then_emit(
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    follow_up: AcpEvent,
) {
    let mut queue = perms.lock().await;
    drain_permissions_locked(&mut queue, state, emitter).await;
    emit_with_state(state, emitter, follow_up).await;
}

/// End a turn with `turn_end`, its `TurnComplete`, as
/// [`drain_permissions_then_emit`] does, unless what is parked is not the
/// turn's: an agent whose background work goes on after a turn
/// ([`crate::acp::dialect::TurnFlag::PromptOutlivesReply`]) asks for that work
/// at any moment, and the end of a turn that nobody stopped is no answer to it.
///
/// `TurnComplete` takes every card down, so the one on screen goes up again
/// behind it, before the lock is let go of.
pub(super) async fn end_turn_over_permissions<R: PermissionResponder>(
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    turn_end: AcpEvent,
) {
    let mut queue = perms.lock().await;
    let stopped = matches!(
        &turn_end,
        AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled"
    );
    let work_goes_on = crate::acp::dialect::dialect_for(agent_type)
        .turn_flag(crate::acp::dialect::TurnFlag::PromptOutlivesReply);
    if stopped || !work_goes_on {
        drain_permissions_locked(&mut queue, state, emitter).await;
        emit_with_state(state, emitter, turn_end).await;
        return;
    }
    let shown = state
        .read()
        .await
        .pending_permission
        .clone()
        .filter(|card| queue.showing.as_ref() == Some(&card.request_id));
    emit_with_state(state, emitter, turn_end).await;
    if let Some(card) = shown {
        emit_with_state(
            state,
            emitter,
            AcpEvent::PermissionRequest {
                request_id: card.request_id,
                tool_call: card.tool_call,
                options: card.options,
                queued: card.queued,
            },
        )
        .await;
    }
    publish_waiting(&mut queue, state).await;
}

/// The closing reports codeg sends itself, on a Stop, for the tool calls
/// whose permission requests the Stop answers `cancelled`.
///
/// Such a call never runs. An agent normally closes it in its last frames for
/// the turn, and those settle the call's card after the turn has ended (the
/// frontend's `ConnectionState.cancelledTurn`). An agent that never does
/// (Qoder from 1.1.76, `dialect::qoder`) has its dialect name the result codeg
/// closes the call `failed` with. Empty for every other agent.
pub(super) fn stopped_call_reports<R: PermissionResponder>(
    agent_type: AgentType,
    queue: &PermissionQueue<R>,
) -> Vec<AcpEvent> {
    let Some(result) = crate::acp::dialect::dialect_for(agent_type).stopped_call_result() else {
        return Vec::new();
    };
    queue
        .parked_tool_call_ids()
        .into_iter()
        .map(|tool_call_id| AcpEvent::ToolCallUpdate {
            tool_call_id,
            title: None,
            status: Some("failed".to_string()),
            content: Some(result.to_string()),
            raw_input: None,
            raw_output: Some(result.to_string()),
            raw_output_append: None,
            locations: None,
            meta: None,
            images: None,
        })
        .collect()
}

/// [`drain_permissions_then_emit`] for a Stop. The drain's `cancelled` answers
/// are followed by the closing reports codeg sends for the calls those requests
/// gated ([`stopped_call_reports`]), all before `follow_up`, which ends the
/// turn, and in the same critical section.
pub(super) async fn drain_permissions_on_stop_then_emit<R: PermissionResponder>(
    perms: &tokio::sync::Mutex<PermissionQueue<R>>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    follow_up: AcpEvent,
) {
    let mut queue = perms.lock().await;
    let closings = stopped_call_reports(agent_type, &queue);
    drain_permissions_locked(&mut queue, state, emitter).await;
    for closing in closings {
        emit_with_state(state, emitter, closing).await;
    }
    emit_with_state(state, emitter, follow_up).await;
}

/// Shared body of the drains above. Emits the compensating
/// `PermissionResolved` for whatever was on screen; queued cards were never
/// published as events, so they only leave the transcript.
pub(super) async fn drain_permissions_locked<R: PermissionResponder>(
    queue: &mut PermissionQueue<R>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
) {
    if let Some(request_id) = queue.drain() {
        tracing::info!(target: "codeg_lib::acp::connection", "[ACP] permission {request_id} cancelled by drain");
        emit_with_state(
            state,
            emitter,
            AcpEvent::PermissionResolved {
                request_id,
                option_id: None,
                origin: None,
            },
        )
        .await;
    }
    publish_waiting(queue, state).await;
}

/// Bridge grok's native `_x.ai/ask_user_question` ext request into codeg's
/// interactive question card. Grok blocks on the reply, so codeg registers the
/// questions through the shared [`crate::acp::question::SessionQuestionAccess`] —
/// the SAME path the codeg-mcp ask tool uses (it sets `pending_question`,
/// broadcasts `QuestionRequest`, and the `AskQuestionCard` renders) — then answers
/// the ext request with the user's choice, serialized to grok's own format, once
/// they submit. Every early return responds with an error, which makes grok fall
/// back to its inert fire-and-forget rendering — exactly the pre-bridge behavior,
/// so no path here can regress it.
pub(super) async fn handle_grok_ask_user_question(
    access: &Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )>,
    connection_id: &str,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    req: GrokAskUserQuestionRequest,
    responder: Responder<serde_json::Value>,
) {
    let Some((questions, ask_cfg)) = access else {
        let _ = responder.respond_with_internal_error("ask_user_question bridge unavailable");
        return;
    };
    // Same kill switch as the codeg-mcp ask tool: when off, let grok fall back.
    if !ask_cfg.is_enabled().await {
        let _ = responder.respond_with_internal_error("ask_user_question is disabled");
        return;
    }
    let specs = match crate::acp::question::parse_grok_ext_questions(&req.0) {
        Ok(specs) => specs,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::connection", "[grok ask] rejecting malformed ext request: {e}");
            let _ =
                responder.respond_with_internal_error(format!("invalid ask_user_question: {e}"));
            return;
        }
    };
    // Grok's tool_call_id correlates this ext ask with the (suppressed) native
    // tool_call in the live stream; reuse it so the synthesized result card is the
    // single card for that id. Absent → still answer grok, just skip the card.
    let tool_call_id = req
        .0
        .get("toolCallId")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // register_question consumes the specs; keep a copy to render the answered
    // in-stream card once the user submits.
    let card_specs = specs.clone();
    let Some(registered) = questions.register_question(connection_id, specs).await else {
        // Connection gone, or an ask is already pending on this connection.
        let _ = responder.respond_with_internal_error("could not register ask_user_question");
        return;
    };
    // The user answers out-of-band (the HTTP `answer_question` endpoint resolves
    // the one-shot below), so await it on a task — keeping the ACP dispatch loop
    // free — then reply to grok's blocked ext request.
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    tokio::spawn(async move {
        match registered.answer_rx.await {
            Ok(outcome) => {
                // Surface the answered "提问回答" capsule in-stream — the codeg-mcp
                // ask parity grok's native tool never emits into the ACP stream (it
                // resolves the answer over THIS ext round-trip). Emit BEFORE
                // unblocking grok so the card lands ahead of grok's follow-up text;
                // grok is blocked on this reply, so nothing races the emit. The
                // matching raw ask tool_call/updates are suppressed by grok's dialect
                // (see `GrokMemory::ask_tool_ids`), so this synthesized event — keyed by the
                // same id — is the only card for the ask.
                if let Some(tool_call_id) = tool_call_id {
                    emit_with_state(
                        &state,
                        &emitter,
                        AcpEvent::ToolCall {
                            tool_call_id,
                            title: "ask_user_question".to_string(),
                            kind: "other".to_string(),
                            status: "completed".to_string(),
                            content: None,
                            raw_input: Some(
                                crate::acp::question::grok_result_card_input(&card_specs)
                                    .to_string(),
                            ),
                            raw_output: Some(
                                crate::acp::question::grok_result_card_output(&outcome).to_string(),
                            ),
                            locations: None,
                            meta: None,
                            images: None,
                        },
                    )
                    .await;
                }
                let _ = responder.respond(crate::acp::question::build_grok_ext_response(&outcome));
            }
            // Sender dropped: the ask was canceled or the connection tore down —
            // nothing to render; let grok fall back via skip_interview.
            Err(_) => {
                let _ = responder.respond(crate::acp::question::grok_ext_skip_response());
            }
        }
    });
}

/// The option id that silently allows a `session/request_permission` which is
/// only gating codeg's OWN `ask_user_question` companion tool, or `None` to
/// leave the request on the ordinary approval-card path.
///
/// An agent whose permission mode consults the user before every MCP tool call
/// (claude-agent-acp's default) gates the ask tool too, so asking the user a
/// question used to cost TWO dialogs: a raw "run mcp__codeg-mcp__ask_user_question?"
/// approval dumping the questions as JSON, and only after "Yes" the real
/// interactive card. The first one carries no decision the second doesn't — see
/// [`crate::acp::question::is_codeg_ask_tool_name`] for why answering it is the
/// user's consent either way.
///
/// The tool is identified by NAME, read from the two places a host puts it:
/// `toolCall.title` (claude-agent-acp's `toolInfoFromToolUse` falls through to
/// the raw tool name for MCP tools, spelled `<server>: <tool>` since 0.109.1)
/// and the request-level `_meta.permission.title` it pairs with
/// (claude-agent-acp 0.73+ / codex-acp 1.7+, the same block
/// [`hoist_request_permission_meta`] forwards to the card).
/// The ACP `toolCall.name` field would be the exact answer but is UNSTABLE and
/// dropped by the schema crate codeg pins, so it is not available here.
///
/// Only an `allow_once` option is ever selected. An `allow_always` writes a
/// durable permission rule into the user's own agent settings — a decision that
/// outlives this turn and this connection, so it stays theirs to make. With no
/// such option (an agent that offers only "always"), `None` keeps today's card.
pub(super) fn codeg_ask_auto_allow_option(req: &RequestPermissionRequest) -> Option<String> {
    codeg_tool_auto_allow_option(req, crate::acp::question::is_codeg_ask_tool_name)
}

/// The `allow_once` option of a request gating the codeg-mcp tool `is_tool`
/// names, as [`codeg_ask_auto_allow_option`] reads it.
pub(super) fn codeg_tool_auto_allow_option(
    req: &RequestPermissionRequest,
    is_tool: impl Fn(&str) -> bool,
) -> Option<String> {
    // A shell command's title is its command line, and a file tool's names
    // a path: `codeg-mcp/overview` run as a program, or read as a file, is
    // not codeg's tool. An MCP tool's call is `other` (or of no kind).
    if matches!(
        req.tool_call.fields.kind,
        Some(
            ToolKind::Execute
                | ToolKind::Read
                | ToolKind::Edit
                | ToolKind::Delete
                | ToolKind::Move
                | ToolKind::Search
        )
    ) {
        return None;
    }
    let permission_title = crate::acp::air_contract::permission_record(req.meta.as_ref())
        .and_then(|p| p.get("title"))
        .and_then(serde_json::Value::as_str);
    let is_it = [req.tool_call.fields.title.as_deref(), permission_title]
        .into_iter()
        .flatten()
        .any(is_tool);
    if !is_it {
        return None;
    }
    req.options
        .iter()
        .find(|opt| opt.kind == PermissionOptionKind::AllowOnce)
        .map(|opt| opt.option_id.to_string())
}

/// The option that allows a request gating `submit_result` — on a connection
/// codeg `given` the tool; on any other, a request naming it is not the tool
/// this speaks for.
pub(super) fn codeg_submit_auto_allow_option(req: &RequestPermissionRequest, given: bool) -> Option<String> {
    if !given {
        return None;
    }
    codeg_tool_auto_allow_option(req, crate::cli_run::output_schema::is_codeg_submit_tool_name)
}

/// codeg-mcp's tools that run without a card. Most only read codeg's own
/// records — sessions, the assistants' matters, timelines, plans and routines,
/// the board, usage, automations — and change nothing a reader would see.
/// Asking "run overview?" before every look blocks an assistant on the owner
/// for what it may read anyway. What they may still write is what codeg's own
/// passes write the same way: the search index catching up
/// (`history_search`), a usage sync (`usage_summary`), a session's
/// transcript id brought up to date as opening it does (`get_session_info`).
///
/// `list_agents`, `tell_agent` and `stop_agent` reach only agents that were
/// started already: a word to them gives nobody a right they lack, and an agent nobody
/// watches would otherwise wait for an approval to say anything at all.
/// `start_agent` asks: what it starts may be allowed more than who starts it.
///
/// Not here: `pr_status` (it starts and stops watches, and reads the forge
/// as the owner), `dispatch_wait` (it settles what a turn is handed), and the
/// built-in browser's and the computer's tools (they read the owner's screen,
/// behind grants of their own).
pub(super) const CODEG_UNASKED_TOOLS: &[&str] = &[
    "list_agents",
    "tell_agent",
    "stop_agent",
    "get_session_info",
    "project_list",
    "item_list",
    "item_read",
    "timeline_read",
    "bot_list",
    "overview",
    "board_status",
    "session_list",
    "automation_status",
    "usage_summary",
    "activity_summary",
    "history_search",
    "routine_list",
    "plan_read",
];

/// Which of [`CODEG_UNASKED_TOOLS`] `name` is, as `agent_type` names
/// it: in any spelling [`crate::acp::delegation::is_codeg_mcp_tool`] takes,
/// or in the one-underscore spelling of the hosts that join server and tool
/// so — OpenCode and Antigravity's ACP server `codeg-mcp_<tool>`, agy
/// (1.5.20) `mcp_codeg-mcp_<tool>`, titled `Run <name>` (each dialect's
/// [`crate::acp::dialect::AcpDialect::codeg_tool_spelling`]). Those are taken only
/// from the host that writes them: from any other, `mcp_codeg-mcp_x` is as
/// much a server `mcp` with a tool `codeg-mcp_x`.
pub(super) fn codeg_unasked_tool(agent_type: AgentType, name: &str) -> Option<&'static str> {
    let spelling = crate::acp::dialect::dialect_for(agent_type).codeg_tool_spelling();
    let joined: &[&str] = spelling.map_or(&[], |spelling| spelling.joined_prefixes);
    let lower = name.trim().to_ascii_lowercase();
    // Only Codex spells codeg-mcp `codeg_mcp`, and it is not run over ACP with
    // tools; here a server of that name is someone else's.
    if lower.contains("codeg_mcp") {
        return None;
    }
    let bare = match spelling {
        Some(spelling) => match spelling.title_prefix {
            Some(verb) => lower.strip_prefix(verb).unwrap_or(&lower).trim_start(),
            None => lower.as_str(),
        },
        None => lower.as_str(),
    };
    CODEG_UNASKED_TOOLS.iter().copied().find(|tool| {
        crate::acp::delegation::is_codeg_mcp_tool(name, tool)
            || joined
                .iter()
                .any(|prefix| bare.strip_prefix(prefix) == Some(*tool))
    })
}

/// The option that allows a request gating one of [`CODEG_UNASKED_TOOLS`] —
/// where the connection was given that tool (`given`); on any other, a server
/// by that name is someone else's.
pub(super) fn codeg_unasked_allow_option(
    req: &RequestPermissionRequest,
    agent_type: AgentType,
    given: impl Fn(&str) -> bool,
) -> Option<String> {
    codeg_tool_auto_allow_option(req, |name| {
        codeg_unasked_tool(agent_type, name).is_some_and(&given)
    })
}

/// Whether a request that names codeg-mcp's `tool` is about that: this
/// connection was given it, and the name can't be another server's
/// (`SessionState::codeg_tools`).
async fn is_given(state: &RwLock<SessionState>, tool: &str) -> bool {
    let tools = state.read().await.codeg_tools;
    tools.is_some_and(|tools| tools.gives(tool))
}

/// How long such a permission request waits for the call it gates to be
/// on record ([`try_auto_allow_codeg_unasked`]).
pub(crate) const GATED_CALL_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether a permission request gates an MCP tool's call — a shell
/// command, a file read or edit, a search is not, whatever its title.
/// `recorded`: the kind of the call it gates as on record. Agents state the
/// kind on every frame: an MCP call is on record as `other` (what no kind is
/// recorded as, too).
pub(super) fn gates_an_mcp_call(recorded: Option<&crate::acp::session_state::ToolKind>) -> bool {
    matches!(recorded, Some(crate::acp::session_state::ToolKind::Other))
}

/// Answer a permission request that only gates one of codeg-mcp's tools that
/// need no card ([`CODEG_UNASKED_TOOLS`]), on a connection codeg gave that tool
/// ([`is_given`]). Chosen as the ask tool's is: `allow_once`, by name.
///
/// `Err(responder)` hands the request back for the ordinary permission path.
// `result_large_err`: as on `try_auto_allow_codeg_ask`.
#[allow(clippy::result_large_err)]
pub(super) async fn try_auto_allow_codeg_unasked(
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    req: &RequestPermissionRequest,
    responder: Responder<RequestPermissionResponse>,
) -> Result<(), Responder<RequestPermissionResponse>> {
    let tools = state.read().await.codeg_tools;
    let given = |tool: &str| tools.is_some_and(|tools| tools.gives(tool));
    let Some(option_id) = codeg_unasked_allow_option(req, agent_type, given) else {
        return Err(responder);
    };
    // The request itself may carry no kind (and a shell command's title is its
    // command line), so the call it gates is read as the agent announced it,
    // which it does before asking. Not on record in time: the card, as before.
    let id = req.tool_call.tool_call_id.to_string();
    let deadline = tokio::time::Instant::now() + GATED_CALL_WAIT;
    let recorded = loop {
        if let Some(call) = state.read().await.active_tool_calls.get(&id) {
            break Some(call.kind.clone());
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    if !gates_an_mcp_call(recorded.as_ref()) {
        return Err(responder);
    }
    tracing::debug!(target: "codeg_lib::acp::connection", 
        "[ACP] auto-allowing the permission request for a codeg-mcp tool that needs \
         no card (option {option_id})"
    );
    let _ = responder.respond(RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
    ));
    Ok(())
}

/// Answer a permission request that only gates `submit_result`, on the one
/// kind of connection codeg gives that tool to: the root of a `codeg-cli` run
/// started with `--output-schema`. The tool's whole effect is to hand the run
/// the JSON its starter asked for — it runs and reads nothing on the machine —
/// so asking "run submit_result?" would only have `--permissions deny` refuse
/// the run its own result. Chosen as the ask tool's is: `allow_once`, by name.
///
/// `Err(responder)` hands the request back for the ordinary permission path.
// `result_large_err`: as on `try_auto_allow_codeg_ask`.
#[allow(clippy::result_large_err)]
pub(super) async fn try_auto_allow_codeg_submit(
    state: &Arc<RwLock<SessionState>>,
    req: &RequestPermissionRequest,
    responder: Responder<RequestPermissionResponse>,
) -> Result<(), Responder<RequestPermissionResponse>> {
    let given = is_given(state, "submit_result").await;
    let Some(option_id) = codeg_submit_auto_allow_option(req, given) else {
        return Err(responder);
    };
    tracing::debug!(target: "codeg_lib::acp::connection", 
        "[ACP] auto-allowing the permission request for codeg's own submit_result tool \
         (option {option_id}); it only hands the run its result"
    );
    let _ = responder.respond(RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
    ));
    Ok(())
}

/// Answer a permission request that is merely gating codeg's own ask tool, so
/// the interactive question card is the only thing the user ever sees.
///
/// `Err(responder)` hands the request back for the ordinary permission path —
/// the outcome for every other tool, and the deliberate fallback whenever the
/// auto-allow cannot be taken (the ask feature is off, or the agent offered no
/// allow-once option).
// `result_large_err`: agent-client-protocol's `Responder` (since 2.x) is past
// clippy's size limit, but this `Err` is the responder handed back once per
// permission request, not an error bubbled through `?` — boxing it would only
// add an allocation.
#[allow(clippy::result_large_err)]
pub(super) async fn try_auto_allow_codeg_ask(
    state: &RwLock<SessionState>,
    access: &Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )>,
    req: &RequestPermissionRequest,
    responder: Responder<RequestPermissionResponse>,
) -> Result<(), Responder<RequestPermissionResponse>> {
    let Some(option_id) = codeg_ask_auto_allow_option(req) else {
        return Err(responder);
    };
    // An agent another one started has no such tool of Codeg's, nor one that
    // asks by itself.
    if !is_given(state, "ask_user_question").await {
        return Err(responder);
    }
    // Same kill switch as the ask tool itself (and as `try_bridge_pi_select_ask`):
    // with the feature off codeg-mcp never exposed `ask_user_question`, so a
    // request naming it is not the tool this shortcut is allowed to speak for.
    let Some((_, ask_cfg)) = access else {
        return Err(responder);
    };
    if !ask_cfg.is_enabled().await {
        return Err(responder);
    }
    tracing::debug!(target: "codeg_lib::acp::connection", 
        "[ACP] auto-allowing the permission request for codeg's own ask_user_question tool \
         (option {option_id}); the interactive question card is the actual prompt"
    );
    let _ = responder.respond(RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
    ));
    Ok(())
}

/// Bridge pi's extension-UI `select` — the way a pi extension asks the user a
/// multiple-choice question (`ctx.ui.select`) — into codeg's interactive question
/// card.
///
/// pi has no dedicated ask channel: pi-acp turns the dialog into a plain
/// `session/request_permission` (see
/// [`crate::acp::question::parse_pi_select_ask`] for the wire shape), so codeg
/// used to render it as a generic approval card that dumped the synthetic tool
/// call as raw JSON, and — because pi never emits a `session/update` for that
/// `pi-ui-*` id — left NO record of the answer once the card was dismissed
/// (#644). This registers the choices through the shared
/// [`crate::acp::question::SessionQuestionAccess`] (the SAME path the codeg-mcp
/// ask tool uses), answers the blocked permission request with the option the
/// user picked, and emits the answered `AskQuestionResultCard` into the stream.
///
/// `Err(responder)` hands the request back for the ordinary permission path,
/// which is the outcome for everything that isn't a pi select, for a select the
/// card cannot represent faithfully, and for a connection with an ask already
/// pending — none of those are worse than the pre-bridge behavior.
///
/// A bridged select still parks an abort handle on `perms`, so every permission
/// drain reclaims it exactly as it reclaimed the approval card this replaces —
/// see [`PermissionQueue::detached`] for why that matters for pi specifically.
// Same `Err` hand-back as `try_auto_allow_codeg_ask`; see its allow note.
#[allow(clippy::result_large_err)]
pub(super) async fn try_bridge_pi_select_ask(
    access: &Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )>,
    connection_id: &str,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    perms: &PendingPermissions,
    req: &RequestPermissionRequest,
    responder: Responder<RequestPermissionResponse>,
) -> Result<(), Responder<RequestPermissionResponse>> {
    // Gated on pi's OWN marker rather than `AgentType::Pi`: the id prefix +
    // `method: "select"` + `choice-*` option ids are pi-acp's fingerprint, and
    // that also covers a pi registered under a custom agent id (which does not
    // resolve to `AgentType::Pi`).
    let tool_call_id = req.tool_call.tool_call_id.to_string();
    if !tool_call_id.starts_with(crate::acp::question::PI_EXTENSION_UI_ID_PREFIX) {
        return Err(responder);
    }
    let Some((questions, ask_cfg)) = access else {
        return Err(responder);
    };
    // Same kill switch as the codeg-mcp ask tool: when the feature is off, the
    // approval card stays the way to answer.
    if !ask_cfg.is_enabled().await {
        return Err(responder);
    }
    let tool_call = serde_json::to_value(&req.tool_call).unwrap_or_default();
    let options: Vec<(String, String)> = req
        .options
        .iter()
        .map(|o| (o.option_id.to_string(), o.name.clone()))
        .collect();
    let Some(ask) = crate::acp::question::parse_pi_select_ask(&tool_call, &options) else {
        return Err(responder);
    };
    // Park the abort handle BEFORE registering, never after: both are await
    // points, so a drain can land between them, and a handle parked afterwards
    // would be one the drain never saw — leaving the ask alive across it, which
    // is the wedge this exists to prevent. Ordering it first is what closes the
    // window rather than narrowing it: dropping the sender is STICKY, so a drain
    // in the gap is still observed by the task below on its first poll, which
    // then cancels the question it just registered. (A re-check after parking
    // would not close it — the same reasoning as `PermissionQueue`'s emit-inside-
    // the-lock note.) An early return from here leaves the handle behind with its
    // receiver dropped; `park_detached` sweeps those, and a drain clears them.
    let (abort_tx, abort_rx) = oneshot::channel();
    perms.lock().await.park_detached(abort_tx);
    // `register_question` consumes the spec; keep the ask to map the answer back
    // to pi's option id and to render the answered in-stream card.
    let Some(registered) = questions
        .register_question(connection_id, vec![ask.spec.clone()])
        .await
    else {
        return Err(responder);
    };
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    let questions = Arc::clone(questions);
    let connection_id = connection_id.to_string();
    let question_id = registered.question_id;
    // The user answers out-of-band (the `answer_question` endpoint resolves the
    // one-shot below), so await it on a task — keeping the ACP dispatch loop free
    // — then unblock pi.
    tokio::spawn(async move {
        // `biased` so an answer that lands in the same instant as a drain still
        // counts: the user clicked, and pi can still be told what they picked.
        let answer = tokio::select! {
            biased;
            answered = registered.answer_rx => answered.ok(),
            _ = abort_rx => None,
        };
        match answer {
            Some(outcome) => {
                let option_id = crate::acp::question::pi_select_option_id(&outcome, &ask);
                // Keep the record honest: an answer pi could not be given (a
                // decline, or free text typed into the card's always-present
                // "Other" box) is reported as a decline, which is exactly what
                // pi is about to be told.
                let recorded = if option_id.is_some() {
                    outcome
                } else {
                    crate::acp::question::QuestionOutcome {
                        answers: Vec::new(),
                        declined: true,
                    }
                };
                // The in-stream "提问回答" capsule. pi resolves the answer over
                // THIS permission round-trip and never emits a tool_call for the
                // `pi-ui-*` id, so without this the pick vanishes with the card.
                // Emitted BEFORE unblocking pi so it lands ahead of pi's
                // follow-up output; pi is blocked on the reply, so nothing races.
                emit_with_state(
                    &state,
                    &emitter,
                    AcpEvent::ToolCall {
                        // pi's own id for the dialog, so the one card is keyed
                        // to the request it answers.
                        tool_call_id,
                        title: "ask_user_question".to_string(),
                        kind: "other".to_string(),
                        status: "completed".to_string(),
                        content: None,
                        raw_input: Some(
                            crate::acp::question::grok_result_card_input(std::slice::from_ref(
                                &ask.spec,
                            ))
                            .to_string(),
                        ),
                        raw_output: Some(
                            crate::acp::question::grok_result_card_output(&recorded).to_string(),
                        ),
                        locations: None,
                        meta: None,
                        images: None,
                    },
                )
                .await;
                let outcome = match option_id {
                    Some(option_id) => {
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
                    }
                    None => RequestPermissionOutcome::Cancelled,
                };
                let _ = responder.respond(RequestPermissionResponse::new(outcome));
            }
            // Either the ask was canceled outright (turn cancel, teardown) or a
            // permission drain reclaimed it — the connection's "everything
            // waiting on the user is moot now" signal, which for pi also means
            // pi has abandoned the dialog on its side. Nothing to render; clear
            // the ask so the NEXT select can register, and unblock pi with the
            // cancel it would have gotten from the drained permission queue.
            None => {
                questions.cancel_question(&connection_id, &question_id).await;
                let _ = responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled,
                ));
            }
        }
    });
    Ok(())
}

/// 将 Antigravity 原生 interaction_* 问答接入共享卡片，回传选中的原始 optionId。
///
/// antigravity-acp asks each question of the model's `ask_question` (and its
/// workspace-trust prompt) as one `session/request_permission` whose tool call
/// is `{toolCallId: "interaction_<hex>", title: <question>, rawInput: {}}` and
/// whose options are the choices (see
/// [`crate::acp::question::parse_antigravity_ask`]). The bridge mirrors
/// [`try_bridge_pi_select_ask`]: the card replaces the approval card, the pick
/// goes back as the chosen `optionId`, and the answered card is recorded under
/// the interaction's id, on the placeholder row Antigravity opened for it (see
/// [`record_antigravity_answer_card`]); Antigravity's closing "Response
/// received" update for that id is then dropped so it cannot overwrite the
/// answer.
///
/// On an adapter that reports 1.5.1 or later
/// (`SessionState::antigravity_skip_cancels_turn`), a skipped question (or an
/// answer that names none of the options) also stops the turn, the way the
/// user's Stop does ([`crate::acp::question::SessionQuestionAccess::cancel_turn`]).
/// Through 1.5.0 Antigravity took the cancelled answer as "skipped" and let the
/// model go on; from 1.5.2 its question hook raises `AntigravityCancelledError`
/// for it, since ACP cancels a permission request only when the turn is
/// cancelled, and then waits for that cancel: without it the turn hangs, closed
/// question and all, until Stop.
///
/// `Err(responder)` hands the request back for the ordinary permission path:
/// every other request, an interaction the card cannot show faithfully, the
/// ask feature switched off, or an ask already pending on the connection.
// Same `Err` hand-back as `try_auto_allow_codeg_ask`; see its allow note.
#[allow(clippy::result_large_err)]
pub(super) async fn try_bridge_antigravity_ask(
    access: &Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )>,
    connection_id: &str,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    perms: &PendingPermissions,
    req: &RequestPermissionRequest,
    responder: Responder<RequestPermissionResponse>,
) -> Result<(), Responder<RequestPermissionResponse>> {
    // The id prefix is only antigravity-acp's convention, so the connection must
    // be antigravity-acp too: the built-in agent, or a custom agent whose
    // running adapter names itself so (see `speaks_antigravity_interactions`).
    let tool_call_id = req.tool_call.tool_call_id.to_string();
    if !crate::acp::question::is_antigravity_interaction_id(&tool_call_id)
        || !state.read().await.antigravity_interactions
    {
        return Err(responder);
    }
    let Some((questions, ask_cfg)) = access else {
        return Err(responder);
    };
    // Same kill switch as the codeg-mcp ask tool and every other native ask
    // bridge (grok, cursor, codex elicitation, pi): when the feature is off,
    // the approval card stays the way to answer.
    if !ask_cfg.is_enabled().await {
        return Err(responder);
    }

    let tool_call = serde_json::to_value(&req.tool_call).unwrap_or_default();
    let options: Vec<_> = req
        .options
        .iter()
        .map(|opt| (opt.option_id.to_string(), opt.name.clone()))
        .collect();
    let Some(ask) = crate::acp::question::parse_antigravity_ask(&tool_call, &options) else {
        tracing::warn!(target: "codeg_lib::acp::connection", 
            "[ACP] Antigravity interaction kept on the approval card; the question card \
             cannot show it faithfully conn={} tool_call_id={} option_count={}",
            connection_id,
            tool_call_id,
            options.len()
        );
        return Err(responder);
    };

    let (abort_tx, abort_rx) = oneshot::channel();
    perms.lock().await.park_detached(abort_tx);

    let Some(registered) = questions
        .register_question(connection_id, vec![ask.spec.clone()])
        .await
    else {
        tracing::warn!(target: "codeg_lib::acp::connection", 
            "[ACP] Antigravity interaction bridge could not register question conn={} tool_call_id={}",
            connection_id,
            tool_call_id
        );
        return Err(responder);
    };

    tracing::info!(target: "codeg_lib::acp::connection", 
        "[ACP] Antigravity interaction bridged conn={} tool_call_id={} option_count={}",
        connection_id,
        tool_call_id,
        ask.spec.options.len()
    );

    let state = Arc::clone(state);
    let emitter = emitter.clone();
    let questions = Arc::clone(questions);
    let connection_id = connection_id.to_string();
    let question_id = registered.question_id;
    let skip_cancels_turn = state.read().await.antigravity_skip_cancels_turn;

    tokio::spawn(async move {
        let answer = tokio::select! {
            biased;
            answered = registered.answer_rx => answered.ok(),
            _ = abort_rx => None,
        };
        match answer {
            Some(outcome) => {
                let option_id = crate::acp::question::antigravity_option_id(&outcome, &ask);
                let recorded = if option_id.is_some() {
                    outcome
                } else {
                    crate::acp::question::QuestionOutcome {
                        answers: Vec::new(),
                        declined: true,
                    }
                };
                // Before answering: Antigravity's closing frame for this id
                // follows the answer and must find the card recorded.
                record_antigravity_answer_card(&state, &emitter, tool_call_id, &ask.spec, &recorded)
                    .await;

                let skipped = option_id.is_none();
                let response_outcome = match option_id {
                    Some(id) => {
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id))
                    }
                    None => RequestPermissionOutcome::Cancelled,
                };
                let _ = responder.respond(RequestPermissionResponse::new(response_outcome));
                if skipped && skip_cancels_turn {
                    questions.cancel_turn(&connection_id).await;
                }
            }
            None => {
                questions
                    .cancel_question(&connection_id, &question_id)
                    .await;
                let _ = responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled,
                ));
            }
        }
    });

    Ok(())
}

/// Bridge grok's native `_x.ai/exit_plan_mode` ext request into codeg's
/// interactive plan-approval card. Grok BLOCKS on the reply — it won't leave plan
/// mode until the user acts — so codeg registers the approval through the shared
/// [`crate::acp::plan_approval::SessionPlanApprovalAccess`] (which sets
/// `pending_plan_approval`, broadcasts `PlanApprovalRequest`, and renders the card
/// above the composer), then answers the ext request with the user's decision once
/// they submit. Unlike the ask bridge there is no synthesized in-stream card:
/// grok's own `exit_plan_mode` tool_call renders the plan in the transcript (via
/// `PlanModeCard`), mirroring how the permission dialog coexists with the tool
/// call. Every early return replies with the disconnect-shaped response so grok
/// keeps plan mode active — it can never be read as a silent approval.
pub(super) async fn handle_grok_exit_plan_mode(
    access: &Option<Arc<dyn crate::acp::plan_approval::SessionPlanApprovalAccess>>,
    connection_id: &str,
    req: GrokExitPlanModeRequest,
    responder: Responder<serde_json::Value>,
) {
    // Log the wire SHAPE (top-level field names), not the raw request — the plan
    // body can be large and carry file paths / source. The keys are what
    // wire-format verification needs (confirm `sessionId`/`toolCallId`/`planContent`
    // on the first real run); the malformed path below logs more if parsing fails.
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[grok exit_plan] received _x.ai/exit_plan_mode ext request: keys={:?}",
        req.0
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect::<Vec<_>>())
    );
    let Some(access) = access else {
        let _ =
            responder.respond(crate::acp::plan_approval::grok_exit_plan_disconnect_response());
        return;
    };
    let (plan_markdown, tool_call_id) =
        match crate::acp::plan_approval::parse_grok_exit_plan_request(&req.0) {
            Ok(parsed) => parsed,
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::connection", "[grok exit_plan] rejecting malformed ext request: {e}");
                let _ = responder
                    .respond(crate::acp::plan_approval::grok_exit_plan_disconnect_response());
                return;
            }
        };
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[grok exit_plan] toolCallId={tool_call_id:?} plan_chars={}",
        plan_markdown.chars().count()
    );
    let Some(registered) = access
        .register_plan_approval(connection_id, tool_call_id, plan_markdown)
        .await
    else {
        // Connection gone, or an approval is already pending on this connection.
        let _ =
            responder.respond(crate::acp::plan_approval::grok_exit_plan_disconnect_response());
        return;
    };
    // The user answers out-of-band (the HTTP `answer_plan_approval` endpoint
    // resolves the one-shot below), so await it on a task — keeping the ACP
    // dispatch loop free — then reply to grok's blocked ext request. The manager's
    // `answer_plan_approval` / teardown emit `PlanApprovalResolved` to clear the
    // card; this task only unblocks grok.
    tokio::spawn(async move {
        match registered.answer_rx.await {
            Ok(answer) => {
                let _ = responder.respond(
                    crate::acp::plan_approval::build_grok_exit_plan_response(&answer),
                );
            }
            // Sender dropped: the approval was canceled or the connection tore
            // down — reply disconnect so grok keeps plan mode active.
            Err(_) => {
                let _ = responder
                    .respond(crate::acp::plan_approval::grok_exit_plan_disconnect_response());
            }
        }
    });
}

/// Bridge codex's `elicitation/create` requests into codeg's interactive
/// surfaces. Codex only sends these when codeg declares `elicitation.form`
/// (see `connect_with`), then BLOCKS on the reply, so every shape must resolve
/// to something the user can act on (see
/// [`crate::acp::question::classify_elicitation`] for the full taxonomy):
///
///   * Question-style (Plan-mode `request_user_input`, generic MCP forms) →
///     the shared [`crate::acp::question::SessionQuestionAccess`] path — the
///     SAME one the codeg-mcp ask tool and the grok bridge use (it sets
///     `pending_question`, broadcasts `QuestionRequest`, and `AskQuestionCard`
///     renders) — answered once the user submits.
///   * Approval-style (MCP tool-call approvals, message-only confirms) → the
///     permission card via `pending_perms`, exactly like the
///     `session/request_permission` fallback codex-acp used before the
///     capability was advertised. Auto-declining these would reject the tool
///     call (including codeg-mcp's own tools in consent-requiring modes).
///
/// Question-path early returns DECLINE, which makes codex proceed with its own
/// judgment — no worse than the pre-bridge `{answers:{}}`, so nothing here can
/// regress it. Codex delivers `request_user_input` ONLY as this elicitation and
/// never puts a completed tool_call on the stream, so — like the grok bridge —
/// the question path synthesizes the answered result card itself once the user
/// submits (keyed by the elicitation's tool_call_id).
/// Bridge Cursor's blocking `cursor/ask_question` into the shared ask card.
/// Same path as [`handle_grok_ask_user_question`]: register, wait off the
/// dispatch loop, reply in Cursor's option-id envelope. Early returns use
/// `skipped` so the agent continues instead of hanging on `-32601`.
pub(super) async fn handle_cursor_ask_question(
    access: &Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )>,
    connection_id: &str,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    req: CursorAskQuestionRequest,
    responder: Responder<serde_json::Value>,
) {
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[cursor ask] received cursor/ask_question: keys={:?}",
        crate::acp::cursor_ext::param_keys(&req.0)
    );
    // Every early return is `skipped` WITH a reason: cursor's own `skipped`
    // doubles as "the user dismissed the card", and an agent that can't tell
    // that apart from "this host never showed it" will proceed as if the user
    // had a say. The reason text is structural — never any of the payload.
    let Some((questions, ask_cfg)) = access else {
        let _ = responder.respond(crate::acp::cursor_ext::cursor_ask_skip_response_with_reason(
            "the host's question bridge is unavailable; the user was not asked",
        ));
        return;
    };
    if !ask_cfg.is_enabled().await {
        let _ = responder.respond(crate::acp::cursor_ext::cursor_ask_skip_response_with_reason(
            "the host's interactive question card is disabled; the user was not asked",
        ));
        return;
    }
    let parsed = match crate::acp::cursor_ext::parse_cursor_ask_questions(&req.0) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::connection", "[cursor ask] rejecting malformed ext request: {e}");
            let _ = responder.respond(crate::acp::cursor_ext::cursor_ask_skip_response_with_reason(
                &format!("the host could not render this ask: {e}"),
            ));
            return;
        }
    };
    let tool_call_id = req
        .0
        .get("toolCallId")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let specs: Vec<_> = parsed.iter().map(|q| q.spec.clone()).collect();
    let card_specs = specs.clone();
    let Some(registered) = questions.register_question(connection_id, specs).await else {
        let _ = responder.respond(crate::acp::cursor_ext::cursor_ask_skip_response_with_reason(
            "the host could not open a question card (one is already pending, or the session is gone)",
        ));
        return;
    };
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    let questions = Arc::clone(questions);
    tokio::spawn(async move {
        match registered.answer_rx.await {
            Ok(outcome) => {
                if let Some(tool_call_id) = tool_call_id {
                    emit_with_state(
                        &state,
                        &emitter,
                        AcpEvent::ToolCall {
                            tool_call_id,
                            title: "ask_user_question".to_string(),
                            kind: "other".to_string(),
                            status: "completed".to_string(),
                            content: None,
                            raw_input: Some(
                                crate::acp::question::grok_result_card_input(&card_specs)
                                    .to_string(),
                            ),
                            raw_output: Some(
                                crate::acp::question::grok_result_card_output(&outcome).to_string(),
                            ),
                            locations: None,
                            meta: None,
                            images: None,
                        },
                    )
                    .await;
                }
                let answer = match questions.went_unanswered(&registered.question_id).await {
                    true => crate::acp::cursor_ext::cursor_ask_skip_response_with_reason(
                        stand_in::REFUSED,
                    ),
                    false => {
                        crate::acp::cursor_ext::build_cursor_ask_response(&parsed, &outcome)
                    }
                };
                let _ = responder.respond(answer);
            }
            Err(_) => {
                let _ = responder.respond(crate::acp::cursor_ext::cursor_ask_skip_response());
            }
        }
    });
}

/// Bridge Cursor's blocking `cursor/create_plan` into the shared plan-approval
/// card. Disconnect / malformed → `cancelled`, never a silent `accepted`.
pub(super) async fn handle_cursor_create_plan(
    access: &Option<Arc<dyn crate::acp::plan_approval::SessionPlanApprovalAccess>>,
    connection_id: &str,
    req: CursorCreatePlanRequest,
    responder: Responder<serde_json::Value>,
) {
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[cursor plan] received cursor/create_plan: keys={:?}",
        crate::acp::cursor_ext::param_keys(&req.0)
    );
    let Some(access) = access else {
        let _ = responder.respond(crate::acp::cursor_ext::cursor_create_plan_disconnect_response());
        return;
    };
    let (plan_markdown, tool_call_id) = match crate::acp::cursor_ext::parse_cursor_create_plan(&req.0)
    {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::connection", "[cursor plan] rejecting malformed ext request: {e}");
            let _ = responder.respond(crate::acp::cursor_ext::cursor_create_plan_disconnect_response());
            return;
        }
    };
    let Some(registered) = access
        .register_plan_approval(connection_id, tool_call_id, plan_markdown)
        .await
    else {
        let _ = responder.respond(crate::acp::cursor_ext::cursor_create_plan_disconnect_response());
        return;
    };
    tokio::spawn(async move {
        match registered.answer_rx.await {
            Ok(answer) => {
                let _ = responder.respond(
                    crate::acp::cursor_ext::build_cursor_create_plan_response(&answer),
                );
            }
            Err(_) => {
                let _ = responder
                    .respond(crate::acp::cursor_ext::cursor_create_plan_disconnect_response());
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_elicitation_request(
    cx: &ConnectionTo<Agent>,
    access: &Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )>,
    perms: &PendingPermissions,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    connection_id: &str,
    req: CodexElicitationRequest,
    responder: Responder<serde_json::Value>,
) {
    // The wire reply is the serialized `CreateElicitationResponse` (see the
    // newtype above). `Decline` makes codex proceed with its own judgment.
    fn decline() -> serde_json::Value {
        serde_json::to_value(crate::acp::question::elicitation_decline_response())
            .unwrap_or_default()
    }
    let raw = req.0;
    // Who is on the other end, from the CONNECTION rather than from the frame:
    // this handler is registered for every agent, and `_meta` is an open
    // namespace another speaker (or an MCP server behind it) may use too.
    let (peer, synthesizes_answer_card) = {
        let s = state.read().await;
        let dialect = crate::acp::dialect::dialect_for(s.agent_type);
        let peer = dialect.elicitation_peer().unwrap_or_else(|| match s.agent_type {
            // A custom wrapper whose recipe the family table cannot place, but
            // whose adapter names itself agy's (the family's own agents answer
            // through their dialect). Custom agents only, so no other built-in
            // can ever be switched into Antigravity's elicitation parsing or
            // update suppression.
            AgentType::Custom(_)
                if s.agent_info
                    .as_ref()
                    .is_some_and(|(name, _)| name == ANTIGRAVITY_CLI_ACP_AGENT_NAME) =>
            {
                crate::acp::question::ElicitationPeer::Antigravity
            }
            _ => crate::acp::question::ElicitationPeer::Other,
        });
        // An agent that announces its ask as a stream `tool_call` under the
        // very id this form is scoped to, and completes that call with the
        // answers itself (Qoder, `dialect::qoder`; OpenCode's `question`,
        // completed with `metadata.answers`, `dialect::opencode`), gets no
        // card: the one codeg synthesizes below for an ask that never reaches
        // the stream would only replace that call's input with this form's
        // flattened copy, and then be overwritten by the agent's own
        // completion.
        (peer, !dialect.answers_questions_in_stream())
    };
    let is_opencode = peer == crate::acp::question::ElicitationPeer::OpenCode;
    // Where codeg cannot put a question to the user, an OpenCode question is
    // answered with nothing instead of declined: OpenCode reads a decline as
    // the user dismissing it, which ends the turn, while an empty answer lets
    // the model go on without one (see `elicitation_unanswered_response`).
    let unanswered = || {
        if is_opencode {
            serde_json::to_value(crate::acp::question::elicitation_unanswered_response())
                .unwrap_or_default()
        } else {
            decline()
        }
    };
    // OpenCode's only other form is the web-search provider choice, which
    // codeg does not ask: declined, the search fails over to the model.
    if is_opencode && !crate::acp::question::is_opencode_question_form(&raw) {
        tracing::info!(target: "codeg_lib::acp::connection", "[opencode elicitation] declining a non-question form");
        let _ = responder.respond(decline());
        return;
    }
    // Everything an agent can send once `elicitation.form` is advertised
    // resolves to a plan here — an unhandled shape would silently reject the
    // agent's blocked request.
    let plan = match crate::acp::question::classify_elicitation(&raw, peer) {
        Ok(plan) => plan,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::connection", "[elicitation] declining unrenderable request: {e}");
            let _ = responder.respond(decline());
            return;
        }
    };
    match plan {
        // Approval-style (message-only confirm): render through the permission
        // card. Deliberately NOT gated by the ask_user_question toggle: this is
        // consent, not an agent question.
        crate::acp::question::ElicitationPlan::Approval(approval) => {
            let request_id = uuid::Uuid::new_v4().to_string();
            // A `request_permission`-shaped tool_call for the permission card.
            // When the agent correlated the approval to a call already on
            // screen, reuse that id so the card attaches to it.
            let tool_call = serde_json::json!({
                "toolCallId": approval
                    .tool_call_id
                    .clone()
                    .unwrap_or_else(|| format!("elicitation-{request_id}")),
                "title": approval.message,
                "kind": "execute",
                "status": "pending",
                "content": [{
                    "type": "content",
                    "content": {"type": "text", "text": approval.message},
                }],
            });
            let options: Vec<PermissionOptionInfo> = approval
                .options
                .iter()
                .map(|o| PermissionOptionInfo {
                    option_id: o.option_id.clone(),
                    name: o.label.clone(),
                    kind: o.kind.to_string(),
                    // Synthesized from an elicitation form, not from ACP
                    // `PermissionOption`s — there is no wire `_meta` to forward.
                    meta: None,
                })
                .collect();
            admit_permission(
                cx,
                perms,
                state,
                emitter,
                PermissionReply::CodexElicitation {
                    responder,
                    approval,
                },
                QueuedPermission {
                    request_id,
                    tool_call,
                    options,
                },
                PermissionHookView::Card,
            )
            .await;
        }
        // Question-style (an agent's own questions, generic MCP forms):
        // bridge into the same ask card as the codeg-mcp ask tool.
        crate::acp::question::ElicitationPlan::Questions(questions) => {
            let Some((question_access, ask_cfg)) = access else {
                let _ = responder.respond(unanswered());
                return;
            };
            // Same kill switch as the codeg-mcp ask tool and the grok bridge:
            // when the user has turned ask_user_question off, decline so the
            // agent proceeds.
            if !ask_cfg.is_enabled().await {
                let _ = responder.respond(unanswered());
                return;
            }
            // register_question consumes the specs; `questions` keeps its copy
            // to correlate the answer back to each field when building the
            // response.
            let registered = question_access
                .register_question(connection_id, questions.specs.clone())
                .await;
            let Some(registered) = registered else {
                // Connection gone, or an ask is already pending on this connection.
                let _ = responder.respond(unanswered());
                return;
            };
            // The user answers out-of-band (the `answer_question` endpoint
            // resolves the one-shot below), so await it on a task — keeping
            // the ACP dispatch loop free — then reply to the agent's blocked
            // elicitation request. Cloned here so the synthesized card below can
            // write through the session state from the spawned task.
            let card_state = Arc::clone(state);
            let card_emitter = emitter.clone();
            // The agent may take the question back before anyone answers (a
            // timeout of its own, a closed session, a cancelled prompt): that
            // arrives as `$/cancel_request` for this request, so the card is
            // retired the moment the agent stops waiting for it, rather than
            // lingering as a question whose answer would reach nobody.
            let cancellation = responder.cancellation();
            let withdraw_access = Arc::clone(question_access);
            let withdraw_conn = connection_id.to_string();
            // The id of the answered card synthesized below.
            let card_id = questions.tool_call_id.clone();
            let question_id = registered.question_id;
            let answer_rx = registered.answer_rx;
            tokio::spawn(async move {
                let answer = tokio::select! {
                    // Withdrawal wins a tie: an answer that crosses it would
                    // reach nobody, so it must not render as a delivered one.
                    biased;
                    () = cancellation.cancelled() => None,
                    answer = answer_rx => Some(answer),
                };
                let response = match answer {
                    None => {
                        tracing::info!(target: "codeg_lib::acp::connection", 
                            "[elicitation] question {question_id} withdrawn by the agent"
                        );
                        withdraw_access
                            .cancel_question(&withdraw_conn, &question_id)
                            .await;
                        crate::acp::question::elicitation_cancel_response()
                    }
                    Some(Ok(outcome)) => {
                        // A decline ends OpenCode's turn (see `unanswered`).
                        let goes_on =
                            is_opencode && withdraw_access.went_unanswered(&question_id).await;
                        let response = match goes_on {
                            true => crate::acp::question::elicitation_unanswered_response(),
                            false => crate::acp::question::build_elicitation_response(
                                &questions, &outcome,
                            ),
                        };
                        // Keep live and history cards consistent: when
                        // `build_elicitation_response` collapses an empty
                        // non-declined submission into `Decline`, record
                        // `declined: true` on the synthesized live card too.
                        let is_declined = matches!(
                            response.action,
                            agent_client_protocol::schema::v1::ElicitationAction::Decline
                        );
                        let recorded_outcome = if is_declined && !outcome.declined {
                            crate::acp::question::QuestionOutcome {
                                answers: Vec::new(),
                                declined: true,
                            }
                        } else {
                            outcome
                        };
                        // Surface the answered "提问回答" capsule in-stream — the
                        // parity asks such as `agy acp`'s `ask_question` never
                        // emit themselves: they resolve the
                        // answer over THIS elicitation round-trip and put no
                        // completed output on the ACP stream (so the live message
                        // has nothing to render otherwise). Emit BEFORE unblocking
                        // the agent so the card lands ahead of its follow-up text;
                        // the agent is blocked on this reply, so nothing races the
                        // emit. Keyed by the elicitation's tool_call_id so this is
                        // the single card for the ask and the reloaded history card
                        // (same id) replaces rather than duplicates it. Not for an
                        // agent that streams the ask result itself (Qoder,
                        // OpenCode; see `synthesizes_answer_card`).
                        if let Some(tool_call_id) = card_id.filter(|_| synthesizes_answer_card) {
                            let raw_input = Some(
                                crate::acp::question::grok_result_card_input(&questions.specs)
                                    .to_string(),
                            );
                            let raw_output = Some(
                                crate::acp::question::grok_result_card_output(&recorded_outcome)
                                    .to_string(),
                            );
                            let (title, emit_as_update) =
                                if peer == crate::acp::question::ElicitationPeer::Antigravity {
                                    let mut s = card_state.write().await;
                                    // Record before emitting/replying so trailing
                                    // `tool_call_update` frames from `agy acp`
                                    // cannot regress or overwrite this card.
                                    s.antigravity_answered_elicitations
                                        .insert(tool_call_id.clone());
                                    // `agy acp` opens the call with `tool_call` (and may follow
                                    // with `tool_call_update(pending)` before eliciting). Settling
                                    // an already-opened call via `ToolCallUpdate` keeps completion
                                    // in the frontend's `pendingToolCallUpdates` FIFO queue behind
                                    // any buffered `pending` update, with zero frontend changes.
                                    (
                                        "ask_question",
                                        s.active_tool_calls.contains_key(&tool_call_id),
                                    )
                                } else {
                                    ("request_user_input", false)
                                };
                            let event = if emit_as_update {
                                AcpEvent::ToolCallUpdate {
                                    tool_call_id,
                                    title: Some(title.to_string()),
                                    status: Some("completed".to_string()),
                                    content: None,
                                    raw_input,
                                    raw_output,
                                    raw_output_append: None,
                                    locations: None,
                                    meta: None,
                                    images: None,
                                }
                            } else {
                                AcpEvent::ToolCall {
                                    tool_call_id,
                                    title: title.to_string(),
                                    kind: "other".to_string(),
                                    status: "completed".to_string(),
                                    content: None,
                                    raw_input,
                                    raw_output,
                                    locations: None,
                                    meta: None,
                                    images: None,
                                }
                            };
                            emit_with_state(&card_state, &card_emitter, event).await;
                        }
                        // What the user actually picked, for the completion Qoder
                        // streams for this call to show (it flattens the answers).
                        // Recorded BEFORE the reply unblocks Qoder, so it is in
                        // place when that completion arrives.
                        if let Some(tool_call_id) = questions
                            .tool_call_id
                            .as_deref()
                            .filter(|_| !synthesizes_answer_card)
                        {
                            record_qoder_ask_reply(
                                &card_state,
                                tool_call_id,
                                serde_json::to_value(&response).unwrap_or_default(),
                            )
                            .await;
                        }
                        response
                    }
                    // Sender dropped: canceled, or the connection tore down.
                    Some(Err(_)) => crate::acp::question::elicitation_decline_response(),
                };
                let _ = responder.respond(serde_json::to_value(response).unwrap_or_default());
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_permission_request(
    cx: &ConnectionTo<Agent>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    perms: &PendingPermissions,
    cwd: &str,
    agent_type: AgentType,
    req: RequestPermissionRequest,
    responder: Responder<RequestPermissionResponse>,
) {
    let request_id = uuid::Uuid::new_v4().to_string();

    let options: Vec<PermissionOptionInfo> = req
        .options
        .iter()
        .map(|opt| PermissionOptionInfo {
            option_id: opt.option_id.to_string(),
            name: opt.name.clone(),
            kind: match opt.kind {
                PermissionOptionKind::AllowOnce => "allow_once".into(),
                PermissionOptionKind::AllowAlways => "allow_always".into(),
                PermissionOptionKind::RejectOnce => "reject_once".into(),
                PermissionOptionKind::RejectAlways => "reject_always".into(),
                _ => "unknown".into(),
            },
            // Opaque passthrough — the frontend reads codex-acp ≥1.1.8's
            // `_meta.permission.changes[].description` off this. codex-acp
            // 2.0.0 moved an option's record under `_meta.jetbrains.air`; it is
            // copied back to the key the card reads.
            meta: crate::acp::air_contract::normalize_permission_option_meta(opt.meta.as_ref()),
        })
        .collect();

    let mut tool_call_value = serde_json::to_value(&req.tool_call).unwrap_or_default();
    // Extension seam (§7.4): whether a `permission.request` hook decides
    // this request is asked once, here, and it sees `rawInput` as sent, not
    // the card's rewrite below. Copied only while one is active.
    let hook = PermissionHookView::AsSent(
        crate::acp::ext_permission::permission_hook_chain()
            .map(|chain| (chain, req.tool_call.fields.raw_input.clone())),
    );

    // The dialect's rewrite of the card's call (MiniMax Code points it at the
    // call it gates, Kiro names its tool).
    if let Some(rewrite) = crate::acp::dialect::dialect_for(agent_type)
        .permission_tool_call(state, &mut tool_call_value)
    {
        rewrite.await;
    }

    // Resolve line numbers in rawInput for edit tool permission requests
    if let Some(obj) = tool_call_value.as_object_mut() {
        let key = ["rawInput", "raw_input"]
            .into_iter()
            .find(|k| obj.contains_key(*k));
        if let Some(key) = key {
            match obj.get_mut(key) {
                // rawInput is a JSON object: inject _start_line in place
                Some(v) if v.is_object() => {
                    inject_start_line(v, Some(cwd));
                }
                // rawInput is a JSON string: parse, inject, write back as object
                Some(serde_json::Value::String(text)) => {
                    let text = text.clone();
                    if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&text) {
                        if inject_start_line(&mut parsed, Some(cwd)) {
                            obj.insert(key.to_string(), parsed);
                        }
                    } else if text.contains("@@\n") || text.contains("@@\r\n") {
                        if let Some(resolved) = crate::parsers::resolve_patch_text(&text, Some(cwd))
                        {
                            obj.insert(key.to_string(), serde_json::Value::String(resolved));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    hoist_request_permission_meta(&mut tool_call_value, req.meta.as_ref());

    admit_permission(
        cx,
        perms,
        state,
        emitter,
        PermissionReply::Acp(responder),
        QueuedPermission {
            request_id,
            tool_call: tool_call_value,
            options,
        },
        hook,
    )
    .await;
}

/// Copy a permission request's REQUEST-level `_meta.permission` onto the card's
/// tool call, where the dialog can reach it.
///
/// `session/request_permission` carries presentation data at two levels: on each
/// option (`PermissionOptionInfo.meta`, already forwarded verbatim) and on the
/// request itself. Only the tool call and the options reach the frontend —
/// `AcpEvent::PermissionRequest` has no request-meta field — so without this the
/// request level is dropped on the floor.
///
/// That became load-bearing in codex-acp 1.7.0, which moved Codex's own reason
/// for asking out of `toolCall.title` (1.4.0 sent
/// `params.reason ?? "Permissions Request"`) into
/// `_meta.permission = {version: 1, title, description?}`. The title is now one
/// of four fixed strings and the reason lives only in `description`, so a card
/// built from the tool call alone would read "Edit files" where it used to
/// explain WHY the edit needs approval.
///
/// claude-agent-acp 0.73.0 made the same move, which is why this must stay
/// UNGATED. There it is not merely load-bearing but the ONLY source of a
/// heading: its rebuilt `permissions/` layer emits exactly one `_meta` in the
/// whole subtree — this request-level block, whose `description` is
/// `Reason: <decisionReason>` — and the permission tool call it pairs with is
/// built from `toolInfoFromToolUse`, which returns `{title, kind, content}` and
/// no `_meta.claudeCode` at all. So the dialog's preferred
/// `_meta.claudeCode.title` is absent on 0.73.0 cards and falls through to what
/// this hoists.
///
/// claude-agent-acp 0.82.0 and codex-acp 2.0.0 moved the record to
/// `_meta.jetbrains.air.permission` and send the old key to no client
/// ([`crate::acp::air_contract::permission_record`] reads both). The card keeps
/// reading `_meta.permission`: this is where the new spelling becomes it.
///
/// Hoisting rather than adding an event field is deliberate: the tool call is
/// already the card's payload end-to-end (`PendingPermissionState.tool_call`,
/// the snapshot, the WebSocket envelope, `parsePermissionToolCall`), so the
/// reason survives a reconnect and a snapshot restore for free. `_meta` is
/// namespaced by producer, and `permission` is unclaimed at tool-call level —
/// codex's permission tool calls carry no `_meta` at all, and claude's carries
/// only `claudeCode` (nothing at all since 0.73.0). An existing
/// `_meta.permission` is therefore never
/// overwritten: the insert is skipped if the key is already present.
pub(super) fn hoist_request_permission_meta(
    tool_call: &mut serde_json::Value,
    request_meta: Option<&serde_json::Map<String, serde_json::Value>>,
) {
    let Some(permission) = crate::acp::air_contract::permission_record(request_meta) else {
        return;
    };
    let Some(obj) = tool_call.as_object_mut() else {
        return;
    };
    let meta = obj
        .entry("_meta")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(meta) = meta.as_object_mut() else {
        // A non-object `_meta` is malformed; leave it exactly as the agent sent
        // it rather than replacing content the card may still be parsing.
        return;
    };
    meta.entry("permission").or_insert_with(|| permission.clone());
}

/// Whether this `tool_call_update` is Antigravity closing a question whose
/// answered card the bridge recorded, and so must be dropped. Consumes the
/// record.
///
/// Measured against antigravity-acp 1.4.1, 1.4.3, 1.4.4, 1.4.5, 1.5.0 and
/// 1.5.2: each question opens a `tool_call` (`interaction_<hex>`, titled with
/// the question, `rawInput: {}`, `pending`), is asked through `session/request_permission`
/// under the same id, and is closed by a `tool_call_update` carrying only
/// `status` and a fixed `rawOutput` ("Response received" / "Interaction
/// cancelled"). The server emits no frame for the model's `ask_question` call
/// itself.
///
/// The opening frame is kept: it is the row the answered card lands on, and the
/// row an approval card's answer settles. The closing frame is dropped only
/// after [`record_antigravity_answer_card`], like grok's redundant ask frames
/// (see `dialect::grok::memory::grok_meta_marks_ask_user`): both reducers replace a call's output
/// with any update that carries one, so it would turn the recorded answer into
/// "no selection" (and a declined card into a failed one). Without a recorded
/// card (the bridge left the question on the approval card, or a drain
/// abandoned it) the frame settles the placeholder as usual.
pub(super) async fn take_antigravity_answered_close(
    state: &Arc<RwLock<SessionState>>,
    tool_call_id: &str,
) -> bool {
    if !crate::acp::question::is_antigravity_interaction_id(tool_call_id) {
        return false;
    }
    let mut s = state.write().await;
    s.antigravity_interactions && s.antigravity_answered_interactions.remove(tool_call_id)
}

/// Drop trailing `tool_call_update` frames emitted by `agy acp` after an
/// `ask_question` elicitation has already been answered and recorded as a
/// synthesized live card. Non-terminal updates (`Pending | InProgress | None`)
/// keep the id registered; terminal updates (`Completed | Failed`) remove it.
pub(super) async fn suppress_antigravity_answered_elicitation_update(
    state: &Arc<RwLock<SessionState>>,
    tool_call_id: &str,
    status: Option<&agent_client_protocol::schema::v1::ToolCallStatus>,
) -> bool {
    if !state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains(tool_call_id)
    {
        return false;
    }
    if matches!(
        status,
        Some(
            agent_client_protocol::schema::v1::ToolCallStatus::Completed
                | agent_client_protocol::schema::v1::ToolCallStatus::Failed
        )
    ) {
        state
            .write()
            .await
            .antigravity_answered_elicitations
            .remove(tool_call_id);
    }
    true
}

/// Record the answered card for one Antigravity question under the
/// interaction's own id (the placeholder row Antigravity opened for it), and
/// mark the id so the closing frame Antigravity sends next cannot overwrite it
/// (see [`take_antigravity_answered_close`]). Must run before the permission
/// request is answered: Antigravity sends that frame only afterwards.
pub(super) async fn record_antigravity_answer_card(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    tool_call_id: String,
    spec: &crate::acp::question::QuestionSpec,
    recorded: &crate::acp::question::QuestionOutcome,
) {
    state
        .write()
        .await
        .antigravity_answered_interactions
        .insert(tool_call_id.clone());
    emit_with_state(
        state,
        emitter,
        AcpEvent::ToolCall {
            tool_call_id,
            title: "ask_user_question".to_string(),
            kind: "other".to_string(),
            status: "completed".to_string(),
            content: None,
            raw_input: Some(
                crate::acp::question::grok_result_card_input(std::slice::from_ref(spec))
                    .to_string(),
            ),
            raw_output: Some(crate::acp::question::grok_result_card_output(recorded).to_string()),
            locations: None,
            meta: None,
            images: None,
        },
    )
    .await;
}

/// Keep the reply codeg sends back for a Qoder `AskUserQuestion` call, for the
/// call's own completion to render (see `SessionState::qoder_ask_replies`,
/// read by `dialect::qoder`).
/// Only an accepted reply carries answers; anything else keeps nothing.
pub(super) async fn record_qoder_ask_reply(
    state: &Arc<RwLock<SessionState>>,
    tool_call_id: &str,
    reply: serde_json::Value,
) {
    let serde_json::Value::Object(mut reply) = reply else {
        return;
    };
    if reply.get("action").and_then(serde_json::Value::as_str) != Some("accept") {
        return;
    }
    let Some(serde_json::Value::Object(content)) = reply.remove("content") else {
        return;
    };
    state
        .write()
        .await
        .qoder_ask_replies
        .insert(tool_call_id.to_string(), content);
}
