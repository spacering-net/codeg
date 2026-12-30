//! The contribution snapshot and its delta stream (extensions plan §8.1), and
//! the host → process requests the interface makes (panel actions, commands;
//! plan §8.2, §8.3).
//!
//! Owner after wave 0: U2.
//!
//! # What it keeps
//!
//! - Per active instance: the manifest's declarative contributions (with
//!   `media` turned into data URLs), and the **current** panel specs and
//!   states, status bar items and navigation badges.
//! - One `generation` for the life of the process (a fresh uuid), and one
//!   `seq` counter in it. The snapshot and every delta (`panel-post`,
//!   `status-bar`, `nav-badge`, activation changes) are numbered from it;
//!   the snapshot is taken atomically with its `seq`.
//! - A buffer of recent deltas, for [`ContributionStore::deltas`]
//!   (`extensions_contribution_deltas`).
//!
//! # Rules
//!
//! - **Commit under the gate**: a `ui/panelPost`, `ui/statusBar` or
//!   `ui/navBadge` from a process is validated first (outside any lock), then
//!   applied, numbered and buffered inside one
//!   `RevocationGate::commit(&[activation], InFlightKind::Contribution, …)`;
//!   a revoked activation's late post is dropped there, before it gets a
//!   `seq`. The event to the clients is emitted after the commit.
//! - Activation changes (published, revoked, replaced) come from the
//!   `ActivationSource` subscription ([`ContributionStore::spawn_background`])
//!   and are themselves numbered deltas, so the frontend's activation table
//!   moves in order with the panel deltas. An activation delta carries no
//!   contributions: when an instance's contributions are replaced wholesale
//!   (enabled, reloaded) an `extensions://changed` with that delta's
//!   `generation` and `seq` follows, and a client whose last *snapshot* is
//!   older refetches.
//! - Never await while holding the store's lock; emitting is synchronous.
//!
//! # Locks
//!
//! The gate comes first: a commit's effect takes the store lock under the
//! gate's read lock, so nothing here calls into the gate while holding the
//! store lock. Events are queued in the store (`outbox`) in `seq` order and
//! sent after the store lock is released, under a separate `emit_order` lock
//! so that two committers cannot send their events out of order.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::{CallOutcome, LogSource};
use codeg_extension::contrib::{
    find_forbidden_key, ActivationChange, ActivationEntry, ContributionDelta, ContributionDeltas,
    ContributionSnapshot, ContributionsChanged, DeltaChange, ExtensionContributions, NavBadge,
    NavBadgeUpdate, PanelPost, PanelSpec, PanelView, StatusBarItem, StatusBarItemUpdate,
    CONTRIBUTIONS_CHANGED_EVENT, CONTRIBUTIONS_DELTA_EVENT, MAX_PANEL_SPEC_BYTES,
    MAX_PANEL_STATE_BYTES, MAX_STATUS_BAR_COMPACT_TEXT_CHARS, MAX_STATUS_BAR_TEXT_CHARS,
    MAX_STATUS_BAR_TOOLTIP_CHARS,
};
use codeg_extension::gate::{InFlightKind, RevocationGate};
use codeg_extension::ids::{ActivationRef, InstanceId, PanelKey};
use codeg_extension::manifest::{Manifest, PackagePath, PanelUi};
use codeg_extension::protocol::{
    CommandInvokeParams, Handlers, InitializeResult, PanelContext, PanelRequestParams,
    COMMAND_INVOKE, PANEL_REQUEST,
};
use codeg_extension::runtime::{
    ActivationSet, ActivationSource, ActiveExtension, ExtensionLifecycle, RequestOptions,
};
use codeg_extension::{ExtError, ExtErrorCode, ExtResult};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::runtime::coordinator::RuntimeObserver;
use super::runtime::process::LogSink;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// How many recent deltas the buffer keeps for
/// [`ContributionStore::deltas`]; older ones make the frontend refetch the
/// snapshot.
pub const DELTA_BUFFER_LEN: usize = 512;

/// How many bytes of deltas the buffer keeps, at most (estimated, see
/// [`SMALL_DELTA_BYTES`]). A panel post carries the whole panel state (up to
/// [`MAX_PANEL_STATE_BYTES`]) and its spec, so [`DELTA_BUFFER_LEN`] of them
/// alone could hold hundreds of megabytes; the oldest go first, and a window
/// that falls behind refetches the snapshot as it does past the count. The
/// newest delta is always kept, however big.
pub const DELTA_BUFFER_BYTES: usize = 32 * 1024 * 1024;

/// What a delta other than a panel post counts for in [`DELTA_BUFFER_BYTES`]:
/// status bar items, badges and activation changes are small and bounded.
const SMALL_DELTA_BYTES: usize = 1024;

/// How long a panel request (`panel/request`) or a command
/// (`command/invoke`) may take (plan §5 "超时").
pub const REQUEST_TIMEOUT: Duration = codeg_extension::protocol::PANEL_REQUEST_TIMEOUT;

/// The largest package image turned into a data URL; a bigger icon is left
/// out of `media` (and logged for the extension).
const MAX_MEDIA_BYTES: u64 = 1024 * 1024;

/// How deep a panel's state may nest: objects and arrays, the state object
/// itself counted as 1. A patch pointer can build a tree far deeper than any
/// parsed value; measuring, cloning or sending such a tree recurses once per
/// level and could overflow the stack, so a post that would go deeper is
/// refused before anything is applied.
const MAX_PANEL_STATE_DEPTH: usize = 64;

/// Whether the user chose to keep an instance's pages mounted, or not to;
/// `None`: never chosen (the manifest's `keepPagesAlive` holds). Asked under
/// the store lock: memory only, and never calling into the store or the
/// gate.
pub type KeepPagesLookup = Arc<dyn Fn(&InstanceId) -> Option<bool> + Send + Sync>;

/// What [`ContributionStore`] needs.
pub struct ContributionDeps {
    /// The host's revocation gate: commits are checked against it.
    pub gate: Arc<RevocationGate>,
    /// The current activations (what the snapshot shows).
    pub activations: Arc<dyn ActivationSource>,
    /// Where `extensions://changed` and `extensions://delta` go.
    pub emitter: EventEmitter,
    /// Where dropped or invalid posts are logged for the extension.
    pub logs: Arc<dyn LogSink>,
    /// The user's choices whether pages stay mounted.
    pub keep_pages: KeepPagesLookup,
}

/// The current state of one instance's interface contributions.
#[derive(Debug)]
struct InstanceContributions {
    /// The activation these contributions belong to.
    active: Arc<ActiveExtension>,
    /// What the snapshot shows of it: the declarative part from the manifest
    /// (media read once, at load) and the current panel specs and states,
    /// status bar items and badges, updated in place.
    view: ExtensionContributions,
    /// What the running process registered handlers for (from its
    /// handshake); `None` while no process of this activation is attached.
    handlers: Option<Handlers>,
}

/// An event waiting to be sent, in `seq` order.
// One value at a time, drained right after the commit that queued it.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
enum Outgoing {
    Delta(ContributionDelta),
    Changed(ContributionsChanged),
}

/// The store's mutable state, under one lock.
#[derive(Debug, Default)]
struct StoreState {
    /// The last `seq` given out.
    seq: u64,
    /// Recent deltas, oldest first, each with its estimated size.
    buffer: VecDeque<(ContributionDelta, usize)>,
    /// The sum of the sizes in `buffer`.
    buffer_bytes: usize,
    /// Per active instance.
    instances: BTreeMap<InstanceId, InstanceContributions>,
    /// Handshakes of activations not loaded yet (a resident process
    /// handshakes before its activation is published): applied on load.
    seeds: HashMap<ActivationRef, InitializeResult>,
    /// Events queued by the commits, sent by [`ContributionStore::flush`].
    outbox: VecDeque<Outgoing>,
}

/// The contributions of every active extension, as the clients see them.
/// One per host.
pub struct ContributionStore {
    deps: ContributionDeps,
    generation: String,
    state: Mutex<StoreState>,
    /// Held while sending queued events, so they leave in `seq` order.
    emit_order: Mutex<()>,
}

impl ContributionStore {
    /// An empty store with a fresh generation.
    pub fn new(deps: ContributionDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            generation: uuid::Uuid::new_v4().to_string(),
            state: Mutex::new(StoreState::default()),
            emit_order: Mutex::new(()),
        })
    }

    /// This process's generation.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// The snapshot (`extensions_contributions`): every active instance's
    /// contributions and current values, the activation table, `seq` and
    /// `etag`, all taken in one critical section. Synchronous; reads package
    /// media from the store's cache (filled when an activation appears).
    pub fn snapshot(&self) -> ContributionSnapshot {
        let (seq, activations, extensions) = {
            let state = self.lock();
            let mut ordered: Vec<&InstanceContributions> = state.instances.values().collect();
            ordered.sort_by(|a, b| chain_order(a.active.instance(), b.active.instance()));
            let activations: Vec<ActivationEntry> = ordered
                .iter()
                .map(|entry| ActivationEntry {
                    instance: entry.active.instance().clone(),
                    activation: entry.active.activation.activation.clone(),
                    revision: entry.active.revision.clone(),
                })
                .collect();
            let extensions: Vec<ExtensionContributions> =
                ordered.iter().map(|entry| entry.view.clone()).collect();
            (state.seq, activations, extensions)
        };
        let etag = content_etag(&activations, &extensions);
        ContributionSnapshot {
            generation: self.generation.clone(),
            seq,
            etag,
            activations,
            extensions,
        }
    }

    /// The buffered deltas after `after` (`extensions_contribution_deltas`).
    /// `complete: false` when `generation` is not this process's, or the
    /// buffer no longer reaches back to `after + 1`.
    pub fn deltas(&self, generation: &str, after: u64) -> ContributionDeltas {
        let incomplete = || ContributionDeltas {
            generation: self.generation.clone(),
            deltas: Vec::new(),
            complete: false,
        };
        if generation != self.generation {
            return incomplete();
        }
        let state = self.lock();
        if after > state.seq {
            // A seq this generation never gave out: the caller is confused.
            return incomplete();
        }
        if after < state.seq {
            let reaches = state
                .buffer
                .front()
                .is_some_and(|(oldest, _)| oldest.seq <= after + 1);
            if !reaches {
                return incomplete();
            }
        }
        let deltas = state
            .buffer
            .iter()
            .filter(|(delta, _)| delta.seq > after)
            .map(|(delta, _)| delta.clone())
            .collect();
        ContributionDeltas {
            generation: self.generation.clone(),
            deltas,
            complete: true,
        }
    }

    /// Commits a `ui/panelPost` from `activation` (called by the gateway's
    /// notification path, M3): validates the panel (declared, declarative),
    /// the spec size and the patch's paths, then applies it under the gate
    /// and emits the numbered delta. A revoked activation's post is dropped;
    /// one that leaves the spec and the state as they were takes no `seq`
    /// and sends nothing (so do same-value status bar items and badges).
    ///
    /// Errors (logged by the caller, never answered): `invalid_params` for a
    /// bad post, `unavailable` when revoked.
    pub fn commit_panel_post(&self, activation: &ActivationRef, post: PanelPost) -> ExtResult<()> {
        let result = self.try_panel_post(activation, post);
        self.note_refused(activation, "ui/panelPost", &result);
        result
    }

    /// Commits a `ui/statusBar` from `activation`: the item must be declared;
    /// text and tooltip are cut to their limits. As
    /// [`ContributionStore::commit_panel_post`] otherwise.
    pub fn commit_status_bar(
        &self,
        activation: &ActivationRef,
        update: StatusBarItemUpdate,
    ) -> ExtResult<()> {
        let result = self.try_status_bar(activation, update);
        self.note_refused(activation, "ui/statusBar", &result);
        result
    }

    /// Commits a `ui/navBadge` from `activation`: only for the panel that
    /// declares `nav: {badge: true}`. As
    /// [`ContributionStore::commit_panel_post`] otherwise.
    pub fn commit_nav_badge(
        &self,
        activation: &ActivationRef,
        update: NavBadgeUpdate,
    ) -> ExtResult<()> {
        let result = self.try_nav_badge(activation, update);
        self.note_refused(activation, "ui/navBadge", &result);
        result
    }

    /// The user's choice whether `instance`'s pages stay mounted may have
    /// changed: shows what holds now, as a numbered delta when it is not
    /// what was shown. Takes no value: it is read under the store lock, here
    /// and when an activation is loaded, so whatever order overlapping
    /// switches and loads come in, the last choice written is shown.
    /// Nothing to do for an instance not loaded (its load reads the choice).
    pub fn refresh_keep_pages_alive(&self, instance: &InstanceId) {
        let Some(activation) = self
            .lock()
            .instances
            .get(instance)
            .map(|entry| entry.active.activation.clone())
        else {
            return;
        };
        // Refused only when that activation is gone meanwhile: the one that
        // follows it reads the choice as it loads.
        let _ = self.commit_change(&activation, |entry| {
            Ok(entry
                .set_keep_pages_alive((self.deps.keep_pages)(instance))
                .map(|change| (change, SMALL_DELTA_BYTES)))
        });
    }

    /// The active extension contributing `key`'s panel, when the panel is
    /// declared by the current activation.
    pub fn panel_owner(&self, key: &PanelKey) -> Option<Arc<ActiveExtension>> {
        let set = self.deps.activations.current();
        let active = set.get(&key.instance)?;
        active.manifest.panel(&key.panel)?;
        Some(Arc::clone(active))
    }

    /// A declarative panel's action (`extensions_panel_request`): finds the
    /// panel's activation, `ensure_running`s it, sends `panel/request`
    /// ([`REQUEST_TIMEOUT`]) and returns what the extension answered as a
    /// [`CallOutcome`].
    ///
    /// Errors (nothing was sent): `not_found` for an unknown or inactive
    /// panel; the extension's own failure is an `Ok(CallOutcome::Error)`.
    pub async fn panel_request(
        &self,
        lifecycle: &dyn ExtensionLifecycle,
        key: &PanelKey,
        name: String,
        input: Option<Value>,
        context: Option<PanelContext>,
    ) -> ExtResult<CallOutcome> {
        let active = self.panel_owner(key).ok_or_else(|| {
            ExtError::not_found(format!("no active extension contributes the panel {key}"))
        })?;
        let handle = lifecycle
            .ensure_running(&active.activation)
            .await
            .map_err(ExtError::from)?;
        if self.lacks_handler(&active.activation, |handlers| {
            handlers.panels.iter().any(|panel| panel == &key.panel)
        }) {
            return Ok(CallOutcome::Error {
                error: ExtError::method_not_found(format!(
                    "extension {} registered no handler for the panel {:?}",
                    key.instance, key.panel
                )),
            });
        }
        let params = PanelRequestParams {
            panel: key.panel.clone(),
            name,
            input,
            context,
        };
        let params = serde_json::to_value(&params)
            .map_err(|error| ExtError::internal(format!("panel/request params: {error}")))?;
        let result = handle
            .request(
                PANEL_REQUEST,
                params,
                RequestOptions::with_timeout(REQUEST_TIMEOUT),
            )
            .await;
        Ok(CallOutcome::from(result))
    }

    /// Runs one of `instance`'s commands (`extensions_command_invoke`: the
    /// command palette, a keybinding, a status bar click): the command must
    /// be declared by the current activation; `ensure_running`, then
    /// `command/invoke` ([`REQUEST_TIMEOUT`]).
    ///
    /// Errors as [`ContributionStore::panel_request`].
    pub async fn command_invoke(
        &self,
        lifecycle: &dyn ExtensionLifecycle,
        instance: &InstanceId,
        command: String,
        args: Option<Value>,
    ) -> ExtResult<CallOutcome> {
        let active = {
            let set = self.deps.activations.current();
            let active = set.get(instance).ok_or_else(|| {
                ExtError::not_found(format!("extension {instance} is not active"))
            })?;
            let declared = active
                .manifest
                .contributes
                .commands
                .iter()
                .any(|declared| declared.id.as_str() == command);
            if !declared {
                return Err(ExtError::not_found(format!(
                    "extension {instance} declares no command {command:?}"
                )));
            }
            Arc::clone(active)
        };
        let handle = lifecycle
            .ensure_running(&active.activation)
            .await
            .map_err(ExtError::from)?;
        if self.lacks_handler(&active.activation, |handlers| {
            handlers.commands.iter().any(|id| id == &command)
        }) {
            return Ok(CallOutcome::Error {
                error: ExtError::method_not_found(format!(
                    "extension {instance} registered no handler for the command {command:?}"
                )),
            });
        }
        let params = serde_json::to_value(CommandInvokeParams { id: command, args })
            .map_err(|error| ExtError::internal(format!("command/invoke params: {error}")))?;
        let result = handle
            .request(
                COMMAND_INVOKE,
                params,
                RequestOptions::with_timeout(REQUEST_TIMEOUT),
            )
            .await;
        Ok(CallOutcome::from(result))
    }

    /// Starts the task that follows the activation source: each new,
    /// replaced or withdrawn activation becomes a numbered activation delta
    /// (and loads or drops that instance's contributions, media included).
    /// Ends when `shutdown` is cancelled.
    pub fn spawn_background(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        let store = Arc::clone(self);
        let mut changes = self.deps.activations.subscribe();
        let task = tokio::spawn(async move {
            // Sets in between may be skipped: every sync diffs the set it is
            // given against what the store holds.
            let first = Arc::clone(&changes.borrow_and_update());
            store.sync(first).await;
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let set = Arc::clone(&changes.borrow_and_update());
                        store.sync(set).await;
                    }
                }
            }
            // The run is ending after its activations were revoked: withdraw
            // what the last change took away, so nothing stale lingers.
            let last = store.deps.activations.current();
            store.sync(last).await;
        });
        vec![task]
    }

    // -- internals --------------------------------------------------------------

    fn lock(&self) -> MutexGuard<'_, StoreState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the queued events in `seq` order. Never called with the store
    /// lock held.
    fn flush(&self) {
        let _order = self
            .emit_order
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pending: Vec<Outgoing> = self.lock().outbox.drain(..).collect();
        for event in pending {
            match event {
                Outgoing::Delta(delta) => {
                    emit_event(&self.deps.emitter, CONTRIBUTIONS_DELTA_EVENT, &delta)
                }
                Outgoing::Changed(changed) => {
                    emit_event(&self.deps.emitter, CONTRIBUTIONS_CHANGED_EVENT, &changed)
                }
            }
        }
    }

    /// Brings the store in line with `set`: loads the instances that are new
    /// or have a new activation (reading their package files outside the
    /// lock), drops the ones that are gone. The live set has the last word,
    /// so a sync working from an older set never undoes a newer one.
    async fn sync(&self, set: Arc<ActivationSet>) {
        let (to_load, to_remove) = {
            let state = self.lock();
            let to_load: Vec<Arc<ActiveExtension>> = set
                .in_chain_order()
                .into_iter()
                .filter(|active| match state.instances.get(active.instance()) {
                    Some(entry) => entry.active.activation != active.activation,
                    None => true,
                })
                .collect();
            let to_remove: Vec<ActivationRef> = state
                .instances
                .iter()
                .filter(|(instance, _)| set.get(instance).is_none())
                .map(|(_, entry)| entry.active.activation.clone())
                .collect();
            (to_load, to_remove)
        };
        if to_load.is_empty() && to_remove.is_empty() {
            return;
        }

        let mut loaded = Vec::with_capacity(to_load.len());
        for active in to_load {
            let logs = Arc::clone(&self.deps.logs);
            let reading = Arc::clone(&active);
            match tokio::task::spawn_blocking(move || load_contributions(&reading, logs.as_ref()))
                .await
            {
                Ok(view) => loaded.push((active, view)),
                Err(error) => tracing::warn!(
                    target: "codeg_lib::extensions::contributions",
                    "[extensions] loading the contributions of {} failed: {error}",
                    active.activation
                ),
            }
        }

        // An instance only leaves the source after its activation was
        // revoked, and a revoked activation never comes back: dropping on a
        // set read now is safe even if the store has moved on since.
        let live = self.deps.activations.current();
        {
            let mut state = self.lock();
            for activation in to_remove {
                if live.get(&activation.instance).is_none() {
                    state.invalidate(&self.generation, &activation);
                }
            }
        }
        // Installing goes through the gate: an activation revoked since the
        // set was read (and perhaps already replaced in the store by a
        // newer one) is not installed.
        for (active, view) in loaded {
            self.install_current(active, view);
        }
        self.flush();
    }

    /// Installs `active`'s freshly loaded contributions, only while it is
    /// still the current activation in the gate (checked in the same
    /// critical section). An activation that is current now is newer than
    /// any other the store holds for the instance (that one was revoked
    /// before it was published), so an install never brings back an older
    /// one. Returns whether `active` is installed. Queues events; the caller
    /// flushes. Call outside the store lock.
    fn install_current(
        &self,
        active: Arc<ActiveExtension>,
        mut view: ExtensionContributions,
    ) -> bool {
        let deps = [active.activation.clone()];
        self.deps
            .gate
            .commit(&deps, InFlightKind::Contribution, |_ticket| {
                let mut state = self.lock();
                // Read under the lock (see `refresh_keep_pages_alive`).
                if let Some(choice) = (self.deps.keep_pages)(active.instance()) {
                    view.keep_pages_alive = choice;
                }
                state.install(
                    &self.generation,
                    Arc::clone(&active),
                    view,
                    self.deps.logs.as_ref(),
                );
                Ok::<(), Infallible>(())
            })
            .is_ok()
    }

    /// The loaded activation `activation`, loading it now when the source
    /// already has it but the background sync has not caught up (a post
    /// right after the publication). Reads package files: call outside any
    /// lock.
    fn active_for(&self, activation: &ActivationRef) -> ExtResult<Arc<ActiveExtension>> {
        {
            let state = self.lock();
            if let Some(entry) = state.instances.get(&activation.instance) {
                if entry.active.activation == *activation {
                    return Ok(Arc::clone(&entry.active));
                }
            }
        }
        let not_active =
            || ExtError::unavailable(format!("extension activation {activation} is not active"));
        let active = {
            let set = self.deps.activations.current();
            match set.get(&activation.instance) {
                Some(active) if active.activation == *activation => Arc::clone(active),
                _ => return Err(not_active()),
            }
        };
        // Read outside every lock; installed only if still current.
        let view = load_contributions(&active, self.deps.logs.as_ref());
        let installed = self.install_current(Arc::clone(&active), view);
        self.flush();
        if installed {
            Ok(active)
        } else {
            Err(not_active())
        }
    }

    /// Applies one change to `activation`'s contributions inside a gate
    /// commit, numbers it and queues its event; then sends it. A change that
    /// leaves everything as it was (`apply` answers `None`) is not numbered
    /// and sends nothing.
    fn commit_change(
        &self,
        activation: &ActivationRef,
        apply: impl FnOnce(&mut InstanceContributions) -> ExtResult<Option<(DeltaChange, usize)>>,
    ) -> ExtResult<()> {
        self.deps
            .gate
            .commit(
                std::slice::from_ref(activation),
                InFlightKind::Contribution,
                |_ticket| {
                    let mut state = self.lock();
                    let entry = match state.instances.get_mut(&activation.instance) {
                        Some(entry) if entry.active.activation == *activation => entry,
                        _ => {
                            return Err(ExtError::unavailable(format!(
                                "extension activation {activation} is not active"
                            )))
                        }
                    };
                    let Some((change, bytes)) = apply(entry)? else {
                        return Ok(());
                    };
                    state.push_sized_delta(
                        &self.generation,
                        activation.instance.clone(),
                        change,
                        bytes,
                    );
                    Ok(())
                },
            )?
            .into_value();
        self.flush();
        Ok(())
    }

    fn try_panel_post(&self, activation: &ActivationRef, post: PanelPost) -> ExtResult<()> {
        let spec_bytes = check_post(&post)?;
        let active = self.active_for(activation)?;
        let panel = active.manifest.panel(&post.panel).ok_or_else(|| {
            ExtError::invalid_params(format!("the manifest declares no panel {:?}", post.panel))
        })?;
        if panel.ui != PanelUi::Declarative {
            return Err(ExtError::invalid_params(format!(
                "the panel {:?} is not declarative",
                post.panel
            )));
        }
        self.commit_change(activation, |entry| entry.post_panel(&post, spec_bytes))
    }

    fn try_status_bar(
        &self,
        activation: &ActivationRef,
        update: StatusBarItemUpdate,
    ) -> ExtResult<()> {
        let active = self.active_for(activation)?;
        let item = status_bar_item(&active.manifest, update)?;
        self.commit_change(activation, |entry| {
            Ok(entry
                .set_status_bar(item)
                .map(|change| (change, SMALL_DELTA_BYTES)))
        })
    }

    fn try_nav_badge(&self, activation: &ActivationRef, update: NavBadgeUpdate) -> ExtResult<()> {
        let active = self.active_for(activation)?;
        let badge = nav_badge(&active.manifest, update)?;
        self.commit_change(activation, |entry| {
            Ok(entry
                .set_nav_badge(badge)
                .map(|change| (change, SMALL_DELTA_BYTES)))
        })
    }

    /// Leaves a line in the extension's own log for a post that was dropped.
    fn note_refused(&self, activation: &ActivationRef, method: &str, result: &ExtResult<()>) {
        if let Err(error) = result {
            let level = if error.is(ExtErrorCode::Unavailable) {
                LogLevel::Debug
            } else {
                LogLevel::Warn
            };
            self.deps.logs.append(
                &activation.instance,
                level,
                LogSource::Host,
                &format!("dropped a {method}: {}", error.message),
            );
        }
    }

    /// Whether the attached process of `activation` told its handlers and
    /// `has` says the one needed is not among them. Unknown handlers (no
    /// handshake seen) count as present.
    fn lacks_handler(&self, activation: &ActivationRef, has: impl Fn(&Handlers) -> bool) -> bool {
        let state = self.lock();
        match state.instances.get(&activation.instance) {
            Some(entry) if entry.active.activation == *activation => entry
                .handlers
                .as_ref()
                .is_some_and(|handlers| !has(handlers)),
            _ => false,
        }
    }
}

impl RuntimeObserver for ContributionStore {
    /// Seeds the status bar items and badges from the handshake. Before the
    /// activation is loaded the handshake is kept and applied on load. Does
    /// not go through the gate (the coordinator may call it from anywhere);
    /// the store's own activation check stands in for it, and a late seed of
    /// a revoked activation is removed with it by the invalidation that
    /// follows.
    fn attached(&self, active: &ActiveExtension, result: &InitializeResult) {
        {
            let mut state = self.lock();
            let StoreState {
                instances, seeds, ..
            } = &mut *state;
            let changes = match instances.get_mut(active.instance()) {
                Some(entry) if entry.active.activation == active.activation => {
                    entry.handlers = Some(result.handlers.clone());
                    entry.seed(result, self.deps.logs.as_ref())
                }
                _ => {
                    seeds.insert(active.activation.clone(), result.clone());
                    Vec::new()
                }
            };
            for change in changes {
                state.push_delta(&self.generation, active.instance().clone(), change);
            }
        }
        self.flush();
    }

    /// Keeps the declared status bar items but hides what the process set,
    /// and clears its badges.
    fn detached(&self, activation: &ActivationRef) {
        {
            let mut state = self.lock();
            state.seeds.remove(activation);
            let changes = match state.instances.get_mut(&activation.instance) {
                Some(entry) if entry.active.activation == *activation => entry.detach(),
                _ => Vec::new(),
            };
            for change in changes {
                state.push_delta(&self.generation, activation.instance.clone(), change);
            }
        }
        self.flush();
    }
}

impl StoreState {
    /// Numbers a small `change` (see [`SMALL_DELTA_BYTES`]), keeps it in the
    /// buffer and queues its event.
    fn push_delta(&mut self, generation: &str, instance: InstanceId, change: DeltaChange) {
        self.push_sized_delta(generation, instance, change, SMALL_DELTA_BYTES);
    }

    /// Numbers `change`, about `bytes` big, keeps it in the buffer (dropping
    /// the oldest past [`DELTA_BUFFER_LEN`] or [`DELTA_BUFFER_BYTES`]) and
    /// queues its event.
    fn push_sized_delta(
        &mut self,
        generation: &str,
        instance: InstanceId,
        change: DeltaChange,
        bytes: usize,
    ) {
        self.seq += 1;
        let delta = ContributionDelta {
            generation: generation.to_owned(),
            seq: self.seq,
            instance,
            change,
        };
        self.buffer.push_back((delta.clone(), bytes));
        self.buffer_bytes = self.buffer_bytes.saturating_add(bytes);
        while self.buffer.len() > DELTA_BUFFER_LEN
            || (self.buffer_bytes > DELTA_BUFFER_BYTES && self.buffer.len() > 1)
        {
            if let Some((_, dropped)) = self.buffer.pop_front() {
                self.buffer_bytes = self.buffer_bytes.saturating_sub(dropped);
            }
        }
        self.outbox.push_back(Outgoing::Delta(delta));
    }

    /// Puts `active`'s freshly loaded contributions in place of whatever the
    /// instance had: an `enabled` or `reloaded` delta, then the refetch
    /// signal (the delta carries no contributions). A no-op when that
    /// activation is already loaded.
    fn install(
        &mut self,
        generation: &str,
        active: Arc<ActiveExtension>,
        view: ExtensionContributions,
        logs: &dyn LogSink,
    ) {
        let instance = active.instance().clone();
        let change = match self.instances.get(&instance) {
            Some(current) if current.active.activation == active.activation => return,
            Some(current) => {
                let replaced = current.active.activation.clone();
                self.seeds.remove(&replaced);
                ActivationChange::Reloaded
            }
            None => ActivationChange::Enabled,
        };
        let mut entry = InstanceContributions {
            active: Arc::clone(&active),
            view,
            handlers: None,
        };
        if let Some(seed) = self.seeds.remove(&active.activation) {
            entry.handlers = Some(seed.handlers.clone());
            // Folded into what the snapshot shows; the refetch carries it.
            entry.seed(&seed, logs);
        }
        self.instances.insert(instance.clone(), entry);
        self.push_delta(
            generation,
            instance,
            DeltaChange::Activation {
                change,
                activation: Some(active.activation.activation.clone()),
                revision: Some(active.revision.clone()),
                reason: None,
            },
        );
        self.outbox
            .push_back(Outgoing::Changed(ContributionsChanged {
                generation: generation.to_owned(),
                seq: self.seq,
            }));
    }

    /// Drops `activation`'s contributions (when they are the instance's
    /// current ones) with an `invalidated` delta.
    fn invalidate(&mut self, generation: &str, activation: &ActivationRef) {
        let loaded = self
            .instances
            .get(&activation.instance)
            .is_some_and(|entry| entry.active.activation == *activation);
        if !loaded {
            return;
        }
        self.instances.remove(&activation.instance);
        self.seeds.remove(activation);
        self.push_delta(
            generation,
            activation.instance.clone(),
            DeltaChange::Activation {
                change: ActivationChange::Invalidated,
                activation: None,
                revision: None,
                // The source does not say why; the frontend does not need it.
                reason: None,
            },
        );
    }
}

impl InstanceContributions {
    fn source(
        &self,
    ) -> (
        codeg_extension::ids::ActivationId,
        codeg_extension::runtime::Revision,
    ) {
        (
            self.active.activation.activation.clone(),
            self.active.revision.clone(),
        )
    }

    /// Applies a validated `ui/panelPost`: the new spec (its `state`, when it
    /// has one, becomes the panel's state), then the state patch. All or
    /// nothing. Answers the delta with its estimated size: `spec_bytes` (as
    /// measured by [`check_post`]) plus the state's, measured here for the
    /// limit anyway; `None` when the spec and the state come out as they
    /// were (nothing to send).
    fn post_panel(
        &mut self,
        post: &PanelPost,
        spec_bytes: usize,
    ) -> ExtResult<Option<(DeltaChange, usize)>> {
        let (activation, revision) = self.source();
        let view = self
            .view
            .panels
            .iter_mut()
            .find(|view| view.panel.id.as_str() == post.panel)
            .ok_or_else(|| {
                ExtError::invalid_params(format!("the manifest declares no panel {:?}", post.panel))
            })?;
        let mut spec = view.spec.clone();
        let mut state = view.state.clone();
        let mut state_changed = false;
        let mut state_bytes = 0;
        if let Some(next) = &post.spec {
            if let Some(initial) = &next.state {
                state = Some(initial.clone());
                state_changed = true;
            }
            spec = Some(next.clone());
        }
        if let Some(patch) = &post.state {
            let mut next = state.take().unwrap_or_default();
            patch.apply(&mut next).map_err(|error| {
                ExtError::invalid_params(format!("panel {:?}: {error}", post.panel))
            })?;
            state = Some(next);
            state_changed = true;
        }
        if spec == view.spec && state == view.state {
            return Ok(None);
        }
        if state_changed {
            if let Some(current) = &state {
                let size = serde_json::to_vec(current)
                    .map(|bytes| bytes.len())
                    .unwrap_or(usize::MAX);
                if size > MAX_PANEL_STATE_BYTES {
                    return Err(ExtError::invalid_params(format!(
                        "panel {:?}: the state would be {size} bytes, more than {MAX_PANEL_STATE_BYTES}",
                        post.panel
                    )));
                }
                state_bytes = size;
            }
        }
        view.spec = spec;
        view.state = state;
        let change = DeltaChange::PanelPost {
            activation,
            revision,
            panel: post.panel.clone(),
            spec: post.spec.clone(),
            state: if state_changed {
                view.state.clone()
            } else {
                None
            },
        };
        let bytes = SMALL_DELTA_BYTES
            .saturating_add(spec_bytes)
            .saturating_add(state_bytes);
        Ok(Some((change, bytes)))
    }

    /// Replaces the declared item `item.id`; `None` when it already is
    /// `item` (nothing to send).
    fn set_status_bar(&mut self, item: StatusBarItem) -> Option<DeltaChange> {
        let (activation, revision) = self.source();
        match self
            .view
            .status_bar
            .iter_mut()
            .find(|current| current.id == item.id)
        {
            Some(current) if *current == item => return None,
            Some(current) => *current = item.clone(),
            None => self.view.status_bar.push(item.clone()),
        }
        Some(DeltaChange::StatusBar {
            activation,
            revision,
            item,
        })
    }

    /// Replaces (or adds) the badge of `badge.panel`; `None` when it already
    /// is `badge` (nothing to send).
    fn set_nav_badge(&mut self, badge: NavBadge) -> Option<DeltaChange> {
        let (activation, revision) = self.source();
        match self
            .view
            .nav_badges
            .iter_mut()
            .find(|current| current.panel == badge.panel)
        {
            Some(current) if *current == badge => return None,
            Some(current) => *current = badge.clone(),
            None => self.view.nav_badges.push(badge.clone()),
        }
        Some(DeltaChange::NavBadge {
            activation,
            revision,
            badge,
        })
    }

    /// Takes the user's `choice` whether the pages stay mounted (`None`: the
    /// manifest's default); `None` when that is what already holds.
    fn set_keep_pages_alive(&mut self, choice: Option<bool>) -> Option<DeltaChange> {
        let keep_pages_alive = choice.unwrap_or(self.active.manifest.keep_pages_alive);
        if self.view.keep_pages_alive == keep_pages_alive {
            return None;
        }
        self.view.keep_pages_alive = keep_pages_alive;
        let (activation, revision) = self.source();
        Some(DeltaChange::KeepPagesAlive {
            activation,
            revision,
            keep_pages_alive,
        })
    }

    /// Applies a handshake's initial status bar and badge values; invalid
    /// ones are skipped and logged for the extension.
    fn seed(&mut self, result: &InitializeResult, logs: &dyn LogSink) -> Vec<DeltaChange> {
        let mut changes = Vec::new();
        for update in &result.status_bar {
            match status_bar_item(&self.active.manifest, update.clone()) {
                Ok(item) => changes.extend(self.set_status_bar(item)),
                Err(error) => logs.append(
                    self.active.instance(),
                    LogLevel::Warn,
                    LogSource::Host,
                    &format!("ignored an initial status bar value: {}", error.message),
                ),
            }
        }
        for update in &result.nav_badges {
            match nav_badge(&self.active.manifest, update.clone()) {
                Ok(badge) => changes.extend(self.set_nav_badge(badge)),
                Err(error) => logs.append(
                    self.active.instance(),
                    LogLevel::Warn,
                    LogSource::Host,
                    &format!("ignored an initial badge value: {}", error.message),
                ),
            }
        }
        changes
    }

    /// The process is gone: its status bar values are hidden (the declared
    /// items stay) and its badges go to 0.
    fn detach(&mut self) -> Vec<DeltaChange> {
        self.handlers = None;
        let mut changes = Vec::new();
        let declared: Vec<StatusBarItem> = self
            .active
            .manifest
            .contributes
            .status_bar
            .iter()
            .map(|item| {
                StatusBarItem::declared(
                    item.id.as_str(),
                    item.alignment,
                    item.popover.as_ref().map(|p| p.as_str().to_owned()),
                )
            })
            .collect();
        for item in declared {
            changes.extend(self.set_status_bar(item));
        }
        let shown: Vec<NavBadge> = self
            .view
            .nav_badges
            .iter()
            .filter(|badge| badge.count > 0)
            .map(|badge| NavBadge {
                panel: badge.panel.clone(),
                count: 0,
                tone: badge.tone,
            })
            .collect();
        for badge in shown {
            changes.extend(self.set_nav_badge(badge));
        }
        changes
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Hook chain order (`ActivationSet::in_chain_order`): by extension id, the
/// installed copy before the development link.
fn chain_order(a: &InstanceId, b: &InstanceId) -> std::cmp::Ordering {
    a.extension_id()
        .cmp(b.extension_id())
        .then_with(|| a.is_dev().cmp(&b.is_dev()))
}

/// What can be checked of a panel post without the manifest: something to
/// post, the spec's size and keys, the patch's pointers and values. Answers
/// the spec's size (0 without one).
fn check_post(post: &PanelPost) -> ExtResult<usize> {
    if post.spec.is_none() && post.state.is_none() {
        return Err(ExtError::invalid_params(
            "a panel post needs a spec, a state, or both",
        ));
    }
    let mut spec_bytes = 0;
    if let Some(spec) = &post.spec {
        let value = serde_json::to_value(spec)
            .map_err(|error| ExtError::invalid_params(format!("the spec: {error}")))?;
        let size = serde_json::to_vec(&value)
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX);
        spec_bytes = size;
        if size > MAX_PANEL_SPEC_BYTES {
            return Err(ExtError::invalid_params(format!(
                "the spec is {size} bytes, more than {MAX_PANEL_SPEC_BYTES}"
            )));
        }
        if let Some(at) = find_forbidden_key(&value) {
            return Err(ExtError::invalid_params(format!(
                "the spec has a forbidden key at {at:?}"
            )));
        }
    }
    if let Some(state) = post.spec.as_ref().and_then(|spec| spec.state.as_ref()) {
        let depth = state_depth(state);
        if depth > MAX_PANEL_STATE_DEPTH {
            return Err(ExtError::invalid_params(format!(
                "the spec's state nests deeper than {MAX_PANEL_STATE_DEPTH} levels"
            )));
        }
    }
    if let Some(patch) = &post.state {
        patch
            .validate()
            .map_err(|error| ExtError::invalid_params(format!("the state patch: {error}")))?;
        // Each write leaves the tree as deep, under its pointer, as the
        // pointer's tokens plus the written value; the rest of the state is
        // untouched (and was within the limit already).
        for (pointer, value) in &patch.0 {
            let depth =
                pointer_depth(pointer).saturating_add(value_depth(value, MAX_PANEL_STATE_DEPTH));
            if depth > MAX_PANEL_STATE_DEPTH {
                return Err(ExtError::invalid_params(format!(
                    "the state patch at {:?} would nest deeper than {MAX_PANEL_STATE_DEPTH} levels",
                    cut(pointer.clone(), 80)
                )));
            }
        }
    }
    Ok(spec_bytes)
}

/// How many objects and arrays nest in `value` (0 for a scalar), counted
/// without recursion; stops counting past `limit` (then answers more than
/// `limit`).
fn value_depth(value: &Value, limit: usize) -> usize {
    let mut deepest = 0;
    let mut stack: Vec<(&Value, usize)> = vec![(value, 0)];
    while let Some((value, above)) = stack.pop() {
        let depth = above + 1;
        match value {
            Value::Object(map) => {
                if depth > limit {
                    return depth;
                }
                deepest = deepest.max(depth);
                stack.extend(map.values().map(|child| (child, depth)));
            }
            Value::Array(items) => {
                if depth > limit {
                    return depth;
                }
                deepest = deepest.max(depth);
                stack.extend(items.iter().map(|child| (child, depth)));
            }
            _ => {}
        }
    }
    deepest
}

/// The depth of a whole panel state (the state object counts as 1).
fn state_depth(state: &serde_json::Map<String, Value>) -> usize {
    let below = MAX_PANEL_STATE_DEPTH.saturating_sub(1);
    1 + state
        .values()
        .map(|value| value_depth(value, below))
        .max()
        .unwrap_or(0)
}

/// How many tokens a JSON Pointer has (`""`: none, `/a/b`: two).
fn pointer_depth(pointer: &str) -> usize {
    pointer.bytes().filter(|byte| *byte == b'/').count()
}

/// The status bar item `update` sets: declared in the manifest, text and
/// tooltip cut to their limits, the click command declared too.
fn status_bar_item(manifest: &Manifest, update: StatusBarItemUpdate) -> ExtResult<StatusBarItem> {
    let declared = manifest
        .contributes
        .status_bar
        .iter()
        .find(|item| item.id.as_str() == update.id)
        .ok_or_else(|| {
            ExtError::invalid_params(format!(
                "the manifest declares no status bar item {:?}",
                update.id
            ))
        })?;
    if let Some(command) = &update.command {
        let known = manifest
            .contributes
            .commands
            .iter()
            .any(|declared| declared.id.as_str() == command.id);
        if !known {
            return Err(ExtError::invalid_params(format!(
                "the status bar item {:?} runs the undeclared command {:?}",
                update.id, command.id
            )));
        }
    }
    let alignment = declared.alignment;
    let popover = declared.popover.as_ref().map(|p| p.as_str().to_owned());
    let update = StatusBarItemUpdate {
        text: cut(update.text, MAX_STATUS_BAR_TEXT_CHARS),
        compact_text: update
            .compact_text
            .map(|text| cut(text, MAX_STATUS_BAR_COMPACT_TEXT_CHARS)),
        tooltip: update
            .tooltip
            .map(|tooltip| cut(tooltip, MAX_STATUS_BAR_TOOLTIP_CHARS)),
        ..update
    };
    Ok(StatusBarItem::updated(alignment, popover, update))
}

/// The badge `update` sets: only on the panel that declares
/// `nav: {badge: true}`.
fn nav_badge(manifest: &Manifest, update: NavBadgeUpdate) -> ExtResult<NavBadge> {
    let allowed = manifest
        .panel(&update.panel)
        .is_some_and(|panel| panel.nav.is_some_and(|nav| nav.badge));
    if !allowed {
        return Err(ExtError::invalid_params(format!(
            "the panel {:?} does not declare a navigation badge",
            update.panel
        )));
    }
    Ok(NavBadge::from(update))
}

/// `text` cut to `max` characters.
fn cut(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max).collect()
    }
}

/// A hash of what the snapshot shows (not of its `seq`).
fn content_etag(activations: &[ActivationEntry], extensions: &[ExtensionContributions]) -> String {
    let bytes = serde_json::to_vec(&(activations, extensions)).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        out.push(hex_digit(byte >> 4));
        out.push(hex_digit(byte & 0x0f));
    }
    out
}

fn hex_digit(nibble: u8) -> char {
    char::from(b"0123456789abcdef"[usize::from(nibble & 0x0f)])
}

// ---------------------------------------------------------------------------
// Loading an activation's contributions (reads package files)
// ---------------------------------------------------------------------------

/// The interface contributions of `active` as a fresh load shows them:
/// declared status bar items (hidden until set), no badges, each declarative
/// panel's spec from its `entry` file, and every package image an icon
/// names as a data URL. Problems are logged for the extension and leave the
/// item out. Blocking file I/O.
fn load_contributions(active: &ActiveExtension, logs: &dyn LogSink) -> ExtensionContributions {
    let manifest = &active.manifest;
    let instance = active.instance();
    let note = |message: String| {
        logs.append(instance, LogLevel::Warn, LogSource::Host, &message);
    };

    let mut media = BTreeMap::new();
    let icons = manifest
        .icon
        .iter()
        .chain(
            manifest
                .contributes
                .panels
                .iter()
                .filter_map(|panel| panel.icon.as_ref()),
        )
        .chain(
            manifest
                .contributes
                .panels
                .iter()
                .flat_map(|panel| panel.actions.iter().map(|action| &action.icon)),
        )
        .chain(
            manifest
                .contributes
                .automation_templates
                .iter()
                .filter_map(|template| template.icon.as_ref()),
        )
        .chain(mount_icons(&manifest.contributes));
    for icon in icons {
        let Some(path) = icon.file() else {
            continue;
        };
        if media.contains_key(path) {
            continue;
        }
        match media_data_url(&active.package_dir, path) {
            Ok(url) => {
                media.insert(path.to_owned(), url);
            }
            Err(problem) => note(format!("the icon {path} was left out: {problem}")),
        }
    }

    let panels = manifest
        .contributes
        .panels
        .iter()
        .map(|panel| {
            let spec = match (panel.ui, &panel.entry) {
                (PanelUi::Declarative, Some(entry)) => {
                    match read_entry_spec(&active.package_dir, entry) {
                        Ok(spec) => Some(spec),
                        Err(problem) => {
                            note(format!(
                                "the spec of the panel {} was not loaded: {problem}",
                                panel.id
                            ));
                            None
                        }
                    }
                }
                _ => None,
            };
            let state = spec.as_ref().and_then(|spec| spec.state.clone());
            PanelView {
                key: PanelKey::new(instance.clone(), panel.id.as_str()),
                panel: panel.clone(),
                spec,
                state,
            }
        })
        .collect();

    // Phase two (plan §8.5): the mount point declarations, with the spec of
    // every timeline item kind that names one read like a panel's.
    let mut mounts =
        codeg_extension::mounts::MountDeclarations::from_contributes(&manifest.contributes);
    for item in &manifest.contributes.timeline_items {
        let Some(path) = &item.spec else {
            continue;
        };
        match read_entry_spec(&active.package_dir, path) {
            Ok(spec) => {
                mounts
                    .timeline_specs
                    .insert(item.id.as_str().to_owned(), spec);
            }
            Err(problem) => note(format!(
                "the spec of the timeline item kind {} was not loaded: {problem}",
                item.id
            )),
        }
    }

    let mut drawings = BTreeMap::new();
    for theme in &manifest.contributes.themes {
        let Some(decor) = &theme.decor else {
            continue;
        };
        for place in decor.ignored() {
            note(format!(
                "the theme {}: decor{place} is left out, this Codeg does not know it",
                theme.id
            ));
        }
        match decor.read_drawings(&active.package_dir) {
            Ok(read) => {
                for (_, place) in read.ignored {
                    note(format!(
                        "the theme {}: {place} is left out, this Codeg does not know it",
                        theme.id
                    ));
                }
                drawings.extend(read.files);
            }
            // The frontend finds its drawings missing and shows the colors.
            Err(problem) => note(format!(
                "the theme {} shows its colors only: {problem}",
                theme.id
            )),
        }
    }

    let status_bar = manifest
        .contributes
        .status_bar
        .iter()
        .map(|item| {
            StatusBarItem::declared(
                item.id.as_str(),
                item.alignment,
                item.popover.as_ref().map(|panel| panel.as_str().to_owned()),
            )
        })
        .collect();

    ExtensionContributions {
        instance: instance.clone(),
        activation: active.activation.activation.clone(),
        revision: active.revision.clone(),
        version: manifest.version.to_string(),
        title: manifest.title.clone(),
        icon: manifest.icon.clone(),
        media,
        themes: manifest.contributes.themes.clone(),
        drawings,
        terminal_themes: manifest.contributes.terminal_themes.clone(),
        quick_messages: manifest.contributes.quick_messages.clone(),
        automation_templates: manifest.contributes.automation_templates.clone(),
        commands: manifest.contributes.commands.clone(),
        settings: manifest.contributes.settings.clone(),
        panels,
        // The manifest's default; the user's choice is applied on install.
        keep_pages_alive: manifest.keep_pages_alive,
        status_bar,
        nav_badges: Vec::new(),
        mounts,
    }
}

/// The icons of the phase-two mount points (plan §8.5) that can name a
/// package image.
fn mount_icons(
    contributes: &codeg_extension::manifest::Contributes,
) -> impl Iterator<Item = &codeg_extension::manifest::IconRef> + '_ {
    contributes
        .attachment_sources
        .iter()
        .filter_map(|item| item.icon.as_ref())
        .chain(
            contributes
                .composer_actions
                .iter()
                .filter_map(|item| item.icon.as_ref()),
        )
        .chain(
            contributes
                .session_actions
                .iter()
                .filter_map(|item| item.icon.as_ref()),
        )
        .chain(
            contributes
                .workspace_actions
                .iter()
                .filter_map(|item| item.icon.as_ref()),
        )
        .chain(
            contributes
                .sidebar_views
                .iter()
                .filter_map(|item| item.icon.as_ref()),
        )
        .chain(
            contributes
                .usage_sources
                .iter()
                .filter_map(|item| item.icon.as_ref()),
        )
}

/// A package image as a `data:` URL.
fn media_data_url(package_dir: &Path, path: &str) -> Result<String, String> {
    let path = PackagePath::new(path).map_err(|error| error.to_string())?;
    let mime = match path.extension().as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        _ => return Err("not a png, jpg, webp, gif or svg image".to_owned()),
    };
    let bytes = path.read(package_dir, MAX_MEDIA_BYTES)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

/// A declarative panel's `entry` spec, checked like a pushed one.
fn read_entry_spec(package_dir: &Path, entry: &PackagePath) -> Result<PanelSpec, String> {
    let limit = u64::try_from(MAX_PANEL_SPEC_BYTES).unwrap_or(u64::MAX);
    let bytes = entry.read(package_dir, limit)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if let Some(at) = find_forbidden_key(&value) {
        return Err(format!("it has a forbidden key at {at:?}"));
    }
    let spec: PanelSpec = serde_json::from_value(value).map_err(|error| error.to_string())?;
    if spec
        .state
        .as_ref()
        .is_some_and(|state| state_depth(state) > MAX_PANEL_STATE_DEPTH)
    {
        return Err(format!(
            "its state nests deeper than {MAX_PANEL_STATE_DEPTH} levels"
        ));
    }
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    use codeg_extension::contrib::PanelStatePatch;
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::testing::{
        activation, active_extension, instance, FakeActivationSource, FakeLifecycle, LifecycleCall,
    };
    use serde_json::json;
    use tokio::sync::broadcast;

    use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};

    /// A [`LogSink`] that keeps every line.
    #[derive(Default)]
    struct RecordingLogs {
        lines: Mutex<Vec<(InstanceId, LogLevel, String)>>,
    }

    impl RecordingLogs {
        fn lines(&self) -> Vec<(InstanceId, LogLevel, String)> {
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl LogSink for RecordingLogs {
        fn append(
            &self,
            instance: &InstanceId,
            level: LogLevel,
            _source: LogSource,
            message: &str,
        ) {
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((instance.clone(), level, message.to_owned()));
        }
    }

    struct Fixture {
        gate: Arc<RevocationGate>,
        source: Arc<FakeActivationSource>,
        logs: Arc<RecordingLogs>,
        store: Arc<ContributionStore>,
        events: broadcast::Receiver<WebEvent>,
        /// The user's choice of every instance.
        keep_pages: Arc<Mutex<Option<bool>>>,
    }

    fn fixture() -> Fixture {
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let events = broadcaster.subscribe();
        let gate = Arc::new(RevocationGate::new());
        let source = FakeActivationSource::new();
        let logs = Arc::new(RecordingLogs::default());
        let keep_pages = Arc::new(Mutex::new(None));
        let store = ContributionStore::new(ContributionDeps {
            gate: Arc::clone(&gate),
            activations: source.clone(),
            emitter: EventEmitter::test_web_only(broadcaster),
            logs: logs.clone(),
            keep_pages: {
                let choice = Arc::clone(&keep_pages);
                Arc::new(move |_: &InstanceId| *choice.lock().expect("choice"))
            },
        });
        Fixture {
            gate,
            source,
            logs,
            store,
            events,
            keep_pages,
        }
    }

    /// A manifest `id` with a runtime and `contributes`.
    fn manifest(id: &str, contributes: Value) -> Arc<Manifest> {
        let value = json!({
            "format": 1,
            "id": id,
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": id },
            "runtime": { "node": ">=20", "main": "dist/index.js" },
            "contributes": contributes
        });
        Arc::new(serde_json::from_value(value).expect("test manifest"))
    }

    /// A board extension: a declarative page panel with a nav badge, a
    /// declarative workspace panel without one, an iframe panel, one status
    /// bar item and one command.
    fn board_manifest(id: &str) -> Arc<Manifest> {
        manifest(
            id,
            json!({
                "panels": [
                    {
                        "id": "board",
                        "title": { "en": "Board" },
                        "placements": ["page"],
                        "nav": { "badge": true },
                        "ui": "declarative"
                    },
                    {
                        "id": "list",
                        "title": { "en": "List" },
                        "icon": "kanban",
                        "placements": ["workspace"],
                        "ui": "declarative"
                    },
                    {
                        "id": "web",
                        "title": { "en": "Web" },
                        "placements": ["workspace"],
                        "ui": "frame",
                        "entry": "ui/web.html"
                    }
                ],
                "statusBar": [{ "id": "count" }],
                "commands": [{ "id": "sync", "title": { "en": "Sync" } }]
            }),
        )
    }

    /// Publishes `active` in the gate and the source, and lets the store
    /// load it.
    async fn activate(f: &Fixture, active: ActiveExtension) {
        f.gate
            .publish(active.activation.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        f.source.activate(active);
        f.store.sync(f.source.current()).await;
    }

    /// Every event sent so far.
    fn drain(events: &mut broadcast::Receiver<WebEvent>) -> Vec<WebEvent> {
        let mut out = Vec::new();
        while let Ok(event) = events.try_recv() {
            out.push(event);
        }
        out
    }

    fn deltas_of(events: &[WebEvent]) -> Vec<ContributionDelta> {
        events
            .iter()
            .filter(|event| event.channel == CONTRIBUTIONS_DELTA_EVENT)
            .map(|event| serde_json::from_value((*event.payload).clone()).expect("delta payload"))
            .collect()
    }

    /// The next delta event, skipping `extensions://changed`.
    async fn next_delta(events: &mut broadcast::Receiver<WebEvent>) -> ContributionDelta {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .expect("a delta within 10 s")
                .expect("the broadcaster is open");
            if event.channel == CONTRIBUTIONS_DELTA_EVENT {
                return serde_json::from_value((*event.payload).clone()).expect("delta payload");
            }
        }
    }

    fn status(id: &str, text: &str) -> StatusBarItemUpdate {
        StatusBarItemUpdate {
            id: id.to_owned(),
            text: text.to_owned(),
            compact_text: None,
            icon: None,
            tone: None,
            tooltip: None,
            command: None,
            hidden: false,
        }
    }

    fn extension_of<'a>(
        snapshot: &'a ContributionSnapshot,
        id: &str,
    ) -> &'a ExtensionContributions {
        snapshot
            .extensions
            .iter()
            .find(|extension| extension.instance.to_string() == id)
            .expect("extension in the snapshot")
    }

    fn panel_of<'a>(extension: &'a ExtensionContributions, id: &str) -> &'a PanelView {
        extension
            .panels
            .iter()
            .find(|view| view.panel.id.as_str() == id)
            .expect("panel in the snapshot")
    }

    fn object(value: Value) -> serde_json::Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    #[test]
    fn contributions_snapshot_is_empty_with_nothing_active() {
        let f = fixture();
        let snapshot = f.store.snapshot();
        assert_eq!(snapshot.generation, f.store.generation());
        assert_eq!(snapshot.seq, 0);
        assert!(snapshot.activations.is_empty());
        assert!(snapshot.extensions.is_empty());
        assert!(!snapshot.etag.is_empty());
    }

    #[tokio::test]
    async fn contributions_snapshot_lists_active_extensions_in_chain_order() {
        let f = fixture();
        activate(
            &f,
            active_extension(activation("acme.b", "b1"), board_manifest("acme.b")),
        )
        .await;
        activate(
            &f,
            active_extension(activation("acme.a", "a1"), board_manifest("acme.a")),
        )
        .await;
        activate(
            &f,
            active_extension(activation("dev:acme.a", "d1"), board_manifest("acme.a")),
        )
        .await;

        let snapshot = f.store.snapshot();
        let order: Vec<String> = snapshot
            .extensions
            .iter()
            .map(|extension| extension.instance.to_string())
            .collect();
        assert_eq!(order, ["acme.a", "dev:acme.a", "acme.b"]);
        let activations: Vec<(String, String)> = snapshot
            .activations
            .iter()
            .map(|entry| {
                (
                    entry.instance.to_string(),
                    entry.activation.as_str().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            activations,
            [
                ("acme.a".to_owned(), "a1".to_owned()),
                ("dev:acme.a".to_owned(), "d1".to_owned()),
                ("acme.b".to_owned(), "b1".to_owned()),
            ]
        );
        for (entry, extension) in snapshot.activations.iter().zip(&snapshot.extensions) {
            assert_eq!(entry.activation, extension.activation);
            assert_eq!(entry.revision, extension.revision);
        }
        assert!(matches!(
            extension_of(&snapshot, "dev:acme.a").revision,
            codeg_extension::runtime::Revision::Dev { .. }
        ));
        assert_eq!(snapshot.seq, 3);
    }

    #[tokio::test]
    async fn contributions_media_becomes_data_urls() {
        let package = tempfile::tempdir().expect("package dir");
        std::fs::create_dir_all(package.path().join("media")).expect("media dir");
        let icon = [0x89, b'P', b'N', b'G', 1, 2, 3];
        let board = [0x89, b'P', b'N', b'G', 4, 5, 6];
        let sync = [0x89, b'P', b'N', b'G', 7, 8, 9];
        std::fs::write(package.path().join("media/icon.png"), icon).expect("icon");
        std::fs::write(package.path().join("media/board.png"), board).expect("board");
        std::fs::write(package.path().join("media/sync.png"), sync).expect("sync");
        let manifest: Arc<Manifest> = Arc::new(
            serde_json::from_value(json!({
                "format": 1,
                "id": "acme.media",
                "version": "1.0.0",
                "codeg": ">=0.0.0",
                "api": 1,
                "title": { "en": "Media" },
                "icon": "media/icon.png",
                "contributes": {
                    "panels": [
                        {
                            "id": "board",
                            "title": { "en": "Board" },
                            "icon": "media/board.png",
                            "placements": ["page"],
                            "ui": "frame",
                            "entry": "ui/board.html",
                            "actions": [
                                { "id": "sync", "title": { "en": "Sync" }, "icon": "media/sync.png" },
                                { "id": "add", "title": { "en": "Add" }, "icon": "plus" }
                            ]
                        },
                        {
                            "id": "list",
                            "title": { "en": "List" },
                            "icon": "kanban",
                            "placements": ["workspace"],
                            "ui": "declarative"
                        }
                    ]
                }
            }))
            .expect("manifest"),
        );
        let mut active = active_extension(activation("acme.media", "m1"), manifest);
        active.package_dir = package.path().to_path_buf();

        let f = fixture();
        activate(&f, active).await;

        let snapshot = f.store.snapshot();
        let extension = extension_of(&snapshot, "acme.media");
        let encode = |bytes: &[u8]| {
            format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )
        };
        assert_eq!(extension.media.len(), 3, "{:?}", extension.media);
        assert_eq!(
            extension.media.get("media/icon.png"),
            Some(&encode(&icon[..]))
        );
        assert_eq!(
            extension.media.get("media/board.png"),
            Some(&encode(&board[..]))
        );
        // A page action's icon too (API 1.3).
        assert_eq!(
            extension.media.get("media/sync.png"),
            Some(&encode(&sync[..]))
        );
        assert!(!extension.media.contains_key("kanban"));
        assert!(!extension.media.contains_key("plus"));
        assert!(f.logs.lines().is_empty(), "{:?}", f.logs.lines());
    }

    /// A theme's drawings go out with it, read at load; ones that cannot be
    /// used are left out and told in the extension's log.
    #[tokio::test]
    async fn contributions_carry_the_drawings_of_themes() {
        let snow = json!({ "box": [8, 8], "shapes": [{ "d": "M0 0L8 8" }] });
        for (text, expected, logged) in [
            (snow.to_string(), Some(snow), 0),
            ("<svg/>".to_owned(), None, 1),
        ] {
            let package = tempfile::tempdir().expect("package dir");
            std::fs::write(package.path().join("snow.json"), text).expect("drawing");
            let manifest: Arc<Manifest> = Arc::new(
                serde_json::from_value(json!({
                    "format": 1,
                    "id": "acme.dusk",
                    "version": "1.0.0",
                    "codeg": ">=0.0.0",
                    "api": 1,
                    "title": { "en": "Dusk" },
                    "contributes": {
                        "themes": [{
                            "id": "dusk",
                            "title": { "en": "Dusk" },
                            "decor": { "art": { "snow": "snow.json" } }
                        }]
                    }
                }))
                .expect("manifest"),
            );
            let mut active = active_extension(activation("acme.dusk", "d1"), manifest);
            active.package_dir = package.path().to_path_buf();
            let f = fixture();
            activate(&f, active).await;

            let snapshot = f.store.snapshot();
            let extension = extension_of(&snapshot, "acme.dusk");
            assert_eq!(extension.themes.len(), 1);
            assert_eq!(extension.drawings.get("snow.json"), expected.as_ref());
            assert_eq!(f.logs.lines().len(), logged, "{:?}", f.logs.lines());
        }
    }

    #[tokio::test]
    async fn contributions_snapshot_and_seq_are_atomic() {
        let f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let base = f.store.snapshot().seq;
        const POSTS: u64 = 300;

        std::thread::scope(|scope| {
            scope.spawn(|| {
                for i in 1..=POSTS {
                    f.store
                        .commit_status_bar(&act, status("count", &i.to_string()))
                        .expect("commit");
                }
            });
            for _ in 0..POSTS {
                let snapshot = f.store.snapshot();
                let item = extension_of(&snapshot, "acme.board")
                    .status_bar
                    .iter()
                    .find(|item| item.id == "count")
                    .expect("declared item")
                    .clone();
                // The item's value and the seq were taken together: the post
                // that wrote value `i` got seq `base + i`.
                let applied = if item.hidden {
                    0
                } else {
                    item.text.parse::<u64>().expect("a number")
                };
                assert_eq!(snapshot.seq, base + applied, "{item:?}");
            }
        });
        assert_eq!(f.store.snapshot().seq, base + POSTS);
    }

    #[tokio::test]
    async fn contributions_panel_post_commits_spec_and_state_with_next_seq() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let before = f.store.snapshot().seq;
        drain(&mut f.events);

        let spec: PanelSpec = serde_json::from_value(json!({
            "root": "main",
            "elements": { "main": { "type": "Text", "props": { "text": "hi" } } },
            "state": { "count": 0 }
        }))
        .expect("spec");
        f.store
            .commit_panel_post(
                &act,
                PanelPost {
                    panel: "board".to_owned(),
                    spec: Some(spec.clone()),
                    state: None,
                },
            )
            .expect("spec post");
        f.store
            .commit_panel_post(
                &act,
                PanelPost {
                    panel: "board".to_owned(),
                    spec: None,
                    state: Some(PanelStatePatch::single("/count", json!(1))),
                },
            )
            .expect("state post");

        let snapshot = f.store.snapshot();
        assert_eq!(snapshot.seq, before + 2);
        let view = panel_of(extension_of(&snapshot, "acme.board"), "board");
        assert_eq!(view.spec.as_ref(), Some(&spec));
        assert_eq!(view.state, Some(object(json!({ "count": 1 }))));

        let deltas = deltas_of(&drain(&mut f.events));
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].seq, before + 1);
        assert_eq!(deltas[1].seq, before + 2);
        assert_eq!(deltas[0].generation, f.store.generation());
        match &deltas[0].change {
            DeltaChange::PanelPost {
                activation,
                panel,
                spec: Some(sent),
                state,
                ..
            } => {
                assert_eq!(activation, &act.activation);
                assert_eq!(panel, "board");
                assert_eq!(sent, &spec);
                assert_eq!(state, &Some(object(json!({ "count": 0 }))));
            }
            other => panic!("unexpected {other:?}"),
        }
        match &deltas[1].change {
            DeltaChange::PanelPost {
                spec: None,
                state: Some(state),
                ..
            } => assert_eq!(state, &object(json!({ "count": 1 }))),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn contributions_keep_pages_follows_the_manifest_then_the_user() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        let manifest = |keep: bool| {
            let mut manifest = (*board_manifest("acme.board")).clone();
            manifest.keep_pages_alive = keep;
            Arc::new(manifest)
        };
        let shown = |f: &Fixture| extension_of(&f.store.snapshot(), "acme.board").keep_pages_alive;
        // Not loaded: nothing to show, its load reads the choice.
        f.store.refresh_keep_pages_alive(&act.instance);
        assert_eq!(f.store.snapshot().seq, 0);

        activate(&f, active_extension(act.clone(), manifest(true))).await;
        assert!(shown(&f), "the manifest's default");
        let before = f.store.snapshot().seq;
        drain(&mut f.events);

        // The user switches it off: one numbered delta, the activation stays.
        *f.keep_pages.lock().expect("choice") = Some(false);
        f.store.refresh_keep_pages_alive(&act.instance);
        // The same again (another window's switch) sends nothing.
        f.store.refresh_keep_pages_alive(&act.instance);
        assert!(!shown(&f));
        let deltas = deltas_of(&drain(&mut f.events));
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0].seq, before + 1);
        assert_eq!(
            deltas[0].change,
            DeltaChange::KeepPagesAlive {
                activation: act.activation.clone(),
                revision: extension_of(&f.store.snapshot(), "acme.board")
                    .revision
                    .clone(),
                keep_pages_alive: false,
            }
        );

        // A new activation is loaded with the choice, whatever its manifest
        // says.
        drop(
            f.gate
                .revoke(&act.instance, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        activate(
            &f,
            active_extension(activation("acme.board", "a2"), manifest(true)),
        )
        .await;
        assert!(!shown(&f));
    }

    #[tokio::test]
    async fn contributions_same_value_posts_take_no_seq_and_send_nothing() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let spec: PanelSpec = serde_json::from_value(json!({
            "root": "main",
            "elements": { "main": { "type": "Text", "props": { "text": "hi" } } },
            "state": { "progress": 1, "rows": [{ "id": "a" }] }
        }))
        .expect("spec");
        let post = |spec: Option<PanelSpec>, state: Option<PanelStatePatch>| PanelPost {
            panel: "board".to_owned(),
            spec,
            state,
        };
        let badge = |count: u32| NavBadgeUpdate {
            panel: "board".to_owned(),
            count: Some(count),
            tone: None,
        };
        f.store
            .commit_panel_post(&act, post(Some(spec.clone()), None))
            .expect("spec post");
        f.store
            .commit_status_bar(&act, status("count", "3"))
            .expect("status");
        f.store.commit_nav_badge(&act, badge(2)).expect("badge");
        let before = f.store.snapshot();
        drain(&mut f.events);

        // The same spec (its state included), the same values at a field,
        // in an array, or as the whole state; the same item and badge.
        f.store
            .commit_panel_post(&act, post(Some(spec.clone()), None))
            .expect("same spec");
        f.store
            .commit_panel_post(
                &act,
                post(None, Some(PanelStatePatch::single("/progress", json!(1)))),
            )
            .expect("same field");
        f.store
            .commit_panel_post(
                &act,
                post(
                    None,
                    Some(PanelStatePatch::single("/rows/0/id", json!("a"))),
                ),
            )
            .expect("same array item");
        f.store
            .commit_panel_post(
                &act,
                post(
                    None,
                    Some(PanelStatePatch::single(
                        "",
                        json!({ "rows": [{ "id": "a" }], "progress": 1 }),
                    )),
                ),
            )
            .expect("same whole state");
        f.store
            .commit_panel_post(
                &act,
                post(
                    Some(spec.clone()),
                    Some(PanelStatePatch::single("/progress", json!(1))),
                ),
            )
            .expect("same spec and field");
        f.store
            .commit_status_bar(&act, status("count", "3"))
            .expect("same status");
        f.store
            .commit_nav_badge(&act, badge(2))
            .expect("same badge");

        let after = f.store.snapshot();
        assert_eq!(after.seq, before.seq);
        assert_eq!(after.extensions, before.extensions);
        assert!(drain(&mut f.events).is_empty());

        // A real change is still numbered and sent, each once.
        f.store
            .commit_panel_post(
                &act,
                post(None, Some(PanelStatePatch::single("/progress", json!(2)))),
            )
            .expect("new field");
        f.store
            .commit_status_bar(&act, status("count", "4"))
            .expect("new status");
        f.store.commit_nav_badge(&act, badge(3)).expect("new badge");
        assert_eq!(f.store.snapshot().seq, before.seq + 3);
        assert_eq!(deltas_of(&drain(&mut f.events)).len(), 3);
    }

    #[tokio::test]
    async fn contributions_revoked_activation_post_is_dropped_before_seq() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let before = f.store.snapshot().seq;
        drain(&mut f.events);

        drop(
            f.gate
                .revoke(&act.instance, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        let error = f
            .store
            .commit_status_bar(&act, status("count", "3"))
            .expect_err("revoked");
        assert!(error.is(ExtErrorCode::Unavailable), "{error:?}");
        let error = f
            .store
            .commit_panel_post(
                &act,
                PanelPost {
                    panel: "board".to_owned(),
                    spec: None,
                    state: Some(PanelStatePatch::single("/x", json!(1))),
                },
            )
            .expect_err("revoked");
        assert!(error.is(ExtErrorCode::Unavailable), "{error:?}");

        assert_eq!(f.store.snapshot().seq, before);
        assert!(drain(&mut f.events).is_empty());
        let snapshot = f.store.snapshot();
        let item = &extension_of(&snapshot, "acme.board").status_bar[0];
        assert!(item.hidden);
    }

    #[tokio::test]
    async fn contributions_post_does_not_install_an_activation_revoked_before_loading() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        // Published, but not loaded by the store yet; then revoked in the
        // gate while the source still lists it.
        f.gate
            .publish(act.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        f.source
            .activate(active_extension(act.clone(), board_manifest("acme.board")));
        drop(
            f.gate
                .revoke(&act.instance, &ExpectedActivation::Current)
                .expect("revoke"),
        );

        let error = f
            .store
            .commit_status_bar(&act, status("count", "3"))
            .expect_err("revoked");
        assert!(error.is(ExtErrorCode::Unavailable), "{error:?}");
        // A background sync working from the stale set installs nothing
        // either.
        f.store.sync(f.source.current()).await;

        let snapshot = f.store.snapshot();
        assert_eq!(snapshot.seq, 0);
        assert!(snapshot.activations.is_empty());
        assert!(drain(&mut f.events).is_empty());

        // The replacement is installed as usual.
        let next = activation("acme.board", "a2");
        activate(
            &f,
            active_extension(next.clone(), board_manifest("acme.board")),
        )
        .await;
        assert_eq!(
            f.store.snapshot().activations[0].activation,
            next.activation
        );
    }

    #[tokio::test]
    async fn contributions_panel_post_refuses_state_deeper_than_the_limit() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let before = f.store.snapshot();
        drain(&mut f.events);

        let mut deep = json!(1);
        for _ in 0..MAX_PANEL_STATE_DEPTH {
            deep = json!({ "a": deep });
        }
        let posts = [
            // A long pointer alone.
            PanelStatePatch::single("/a".repeat(MAX_PANEL_STATE_DEPTH + 1), json!(1)),
            // A deep value alone.
            PanelStatePatch::single("/x", deep.clone()),
            // Pointer and value each within the limit, over it together.
            PanelStatePatch::single("/a".repeat(MAX_PANEL_STATE_DEPTH / 2), deep),
        ];
        for patch in posts {
            let error = f
                .store
                .commit_panel_post(
                    &act,
                    PanelPost {
                        panel: "board".to_owned(),
                        spec: None,
                        state: Some(patch),
                    },
                )
                .expect_err("too deep");
            assert!(error.is(ExtErrorCode::InvalidParams), "{error:?}");
        }
        let after = f.store.snapshot();
        assert_eq!(after.seq, before.seq);
        assert_eq!(after.etag, before.etag);
        assert!(drain(&mut f.events).is_empty());

        // At the limit it is applied.
        f.store
            .commit_panel_post(
                &act,
                PanelPost {
                    panel: "board".to_owned(),
                    spec: None,
                    state: Some(PanelStatePatch::single(
                        "/a".repeat(MAX_PANEL_STATE_DEPTH),
                        json!(1),
                    )),
                },
            )
            .expect("at the limit");
        assert_eq!(f.store.snapshot().seq, before.seq + 1);
    }

    #[tokio::test]
    async fn contributions_panel_post_rejects_proto_paths_and_oversized_specs() {
        let mut f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let before = f.store.snapshot();
        drain(&mut f.events);

        let through_proto = PanelPost {
            panel: "board".to_owned(),
            spec: None,
            state: Some(PanelStatePatch::single("/__proto__/x", json!(1))),
        };
        let proto_value = PanelPost {
            panel: "board".to_owned(),
            spec: None,
            state: Some(PanelStatePatch::single(
                "/a",
                json!({ "__proto__": { "polluted": true } }),
            )),
        };
        let huge: PanelSpec = serde_json::from_value(json!({
            "root": "main",
            "elements": {
                "main": { "type": "Text", "props": { "text": "x".repeat(MAX_PANEL_SPEC_BYTES) } }
            }
        }))
        .expect("spec");
        let oversized = PanelPost {
            panel: "board".to_owned(),
            spec: Some(huge),
            state: None,
        };
        let proto_spec: PanelSpec = serde_json::from_value(json!({
            "root": "main",
            "elements": { "main": { "type": "Text", "props": { "__proto__": {} } } }
        }))
        .expect("spec");
        let proto_in_spec = PanelPost {
            panel: "board".to_owned(),
            spec: Some(proto_spec),
            state: None,
        };

        for post in [through_proto, proto_value, oversized, proto_in_spec] {
            let error = f.store.commit_panel_post(&act, post).expect_err("refused");
            assert!(error.is(ExtErrorCode::InvalidParams), "{error:?}");
        }
        let after = f.store.snapshot();
        assert_eq!(after.seq, before.seq);
        assert_eq!(after.etag, before.etag);
        assert!(drain(&mut f.events).is_empty());
        // Each refusal is in the extension's log.
        assert_eq!(f.logs.lines().len(), 4);
    }

    #[tokio::test]
    async fn contributions_panel_post_to_undeclared_or_frame_panel_is_rejected() {
        let f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let before = f.store.snapshot().seq;

        for panel in ["nope", "web"] {
            let error = f
                .store
                .commit_panel_post(
                    &act,
                    PanelPost {
                        panel: panel.to_owned(),
                        spec: None,
                        state: Some(PanelStatePatch::single("/x", json!(1))),
                    },
                )
                .expect_err(panel);
            assert!(error.is(ExtErrorCode::InvalidParams), "{panel}: {error:?}");
        }
        assert_eq!(f.store.snapshot().seq, before);
    }

    #[tokio::test]
    async fn contributions_status_bar_requires_declared_item_and_cuts_text() {
        let f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;

        let error = f
            .store
            .commit_status_bar(&act, status("other", "x"))
            .expect_err("undeclared");
        assert!(error.is(ExtErrorCode::InvalidParams), "{error:?}");

        let mut update = status("count", &"é".repeat(100));
        update.tooltip = Some("t".repeat(600));
        f.store.commit_status_bar(&act, update).expect("commit");

        let snapshot = f.store.snapshot();
        let item = &extension_of(&snapshot, "acme.board").status_bar[0];
        assert_eq!(item.id, "count");
        assert!(!item.hidden);
        assert_eq!(item.text.chars().count(), MAX_STATUS_BAR_TEXT_CHARS);
        assert_eq!(
            item.tooltip
                .as_deref()
                .map(|tooltip| tooltip.chars().count()),
            Some(MAX_STATUS_BAR_TOOLTIP_CHARS)
        );
    }

    #[tokio::test]
    async fn contributions_nav_badge_only_for_nav_badge_panel() {
        let f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;

        let error = f
            .store
            .commit_nav_badge(
                &act,
                NavBadgeUpdate {
                    panel: "list".to_owned(),
                    count: Some(2),
                    tone: None,
                },
            )
            .expect_err("no nav badge");
        assert!(error.is(ExtErrorCode::InvalidParams), "{error:?}");

        f.store
            .commit_nav_badge(
                &act,
                NavBadgeUpdate {
                    panel: "board".to_owned(),
                    count: Some(3),
                    tone: None,
                },
            )
            .expect("badge");
        let badges = extension_of(&f.store.snapshot(), "acme.board")
            .nav_badges
            .clone();
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].panel, "board");
        assert_eq!(badges[0].count, 3);

        f.store
            .commit_nav_badge(
                &act,
                NavBadgeUpdate {
                    panel: "board".to_owned(),
                    count: Some(0),
                    tone: None,
                },
            )
            .expect("hide");
        let badges = extension_of(&f.store.snapshot(), "acme.board")
            .nav_badges
            .clone();
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].count, 0);
    }

    #[tokio::test]
    async fn contributions_activation_changes_are_numbered_deltas() {
        let mut f = fixture();
        let run = CancellationToken::new();
        let tasks = f.store.spawn_background(run.clone());
        let id = instance("acme.board");

        let first = activation("acme.board", "a1");
        f.gate
            .publish(first.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        f.source.activate(active_extension(
            first.clone(),
            board_manifest("acme.board"),
        ));
        let enabled = next_delta(&mut f.events).await;
        assert_eq!(enabled.seq, 1);
        assert!(matches!(
            &enabled.change,
            DeltaChange::Activation {
                change: ActivationChange::Enabled,
                activation: Some(a),
                revision: Some(_),
                ..
            } if a == &first.activation
        ));
        assert_eq!(
            f.store.snapshot().activations[0].activation,
            first.activation
        );

        let second = activation("acme.board", "a2");
        drop(
            f.gate
                .revoke(&id, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        f.gate
            .publish(second.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        f.source.activate(active_extension(
            second.clone(),
            board_manifest("acme.board"),
        ));
        let reloaded = next_delta(&mut f.events).await;
        assert_eq!(reloaded.seq, 2);
        assert!(matches!(
            &reloaded.change,
            DeltaChange::Activation {
                change: ActivationChange::Reloaded,
                activation: Some(a),
                ..
            } if a == &second.activation
        ));
        assert_eq!(
            f.store.snapshot().activations[0].activation,
            second.activation
        );

        drop(
            f.gate
                .revoke(&id, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        f.source.deactivate(&id);
        let invalidated = next_delta(&mut f.events).await;
        assert_eq!(invalidated.seq, 3);
        assert!(matches!(
            &invalidated.change,
            DeltaChange::Activation {
                change: ActivationChange::Invalidated,
                activation: None,
                ..
            }
        ));
        let snapshot = f.store.snapshot();
        assert_eq!(snapshot.seq, 3);
        assert!(snapshot.activations.is_empty());
        assert!(snapshot.extensions.is_empty());

        run.cancel();
        for task in tasks {
            tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .expect("the task ends")
                .expect("the task did not panic");
        }
    }

    #[tokio::test]
    async fn contributions_deltas_after_seq_and_gap_detection() {
        let f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        for i in 0..5 {
            f.store
                .commit_status_bar(&act, status("count", &i.to_string()))
                .expect("commit");
        }
        assert_eq!(f.store.snapshot().seq, 6);

        let generation = f.store.generation().to_owned();
        let tail = f.store.deltas(&generation, 3);
        assert!(tail.complete);
        assert_eq!(tail.generation, generation);
        let seqs: Vec<u64> = tail.deltas.iter().map(|delta| delta.seq).collect();
        assert_eq!(seqs, [4, 5, 6]);
        let current = f.store.deltas(&generation, 6);
        assert!(current.complete);
        assert!(current.deltas.is_empty());

        for i in 0..DELTA_BUFFER_LEN + 10 {
            f.store
                .commit_status_bar(&act, status("count", &i.to_string()))
                .expect("commit");
        }
        let latest = f.store.snapshot().seq;
        let stale = f.store.deltas(&generation, 3);
        assert!(!stale.complete);
        assert!(stale.deltas.is_empty());
        let recent = f.store.deltas(&generation, latest - 1);
        assert!(recent.complete);
        assert_eq!(recent.deltas.len(), 1);
        assert_eq!(recent.deltas[0].seq, latest);

        let other = f.store.deltas("another-generation", 0);
        assert!(!other.complete);
        assert!(other.deltas.is_empty());
        assert_eq!(other.generation, generation);
    }

    #[tokio::test]
    async fn contributions_delta_buffer_is_bounded_by_bytes() {
        let f = fixture();
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let generation = f.store.generation().to_owned();
        let before = f.store.snapshot().seq;

        // Each post carries the whole ~900 KB state: far fewer than
        // DELTA_BUFFER_LEN of them overflow DELTA_BUFFER_BYTES.
        let blob = "x".repeat(900 * 1024);
        let posts = DELTA_BUFFER_BYTES / blob.len() + 8;
        assert!(posts < DELTA_BUFFER_LEN);
        for i in 0..posts {
            f.store
                .commit_panel_post(
                    &act,
                    PanelPost {
                        panel: "board".to_owned(),
                        spec: None,
                        state: Some(PanelStatePatch::single(
                            "/blob",
                            json!(format!("{i}{blob}")),
                        )),
                    },
                )
                .expect("post");
        }
        let latest = f.store.snapshot().seq;
        assert_eq!(latest, before + posts as u64);
        {
            let state = f.store.lock();
            assert!(state.buffer.len() < posts, "the oldest were dropped");
            assert!(state.buffer_bytes <= DELTA_BUFFER_BYTES);
            assert_eq!(
                state.buffer_bytes,
                state.buffer.iter().map(|(_, bytes)| bytes).sum::<usize>()
            );
        }

        // A window that fell behind past the dropped ones is told to refetch
        // the snapshot; a recent one still catches up from the buffer.
        let stale = f.store.deltas(&generation, before);
        assert!(!stale.complete);
        assert!(stale.deltas.is_empty());
        let recent = f.store.deltas(&generation, latest - 2);
        assert!(recent.complete);
        let seqs: Vec<u64> = recent.deltas.iter().map(|delta| delta.seq).collect();
        assert_eq!(seqs, [latest - 1, latest]);
    }

    #[tokio::test]
    async fn contributions_handshake_seeds_status_bar_and_badges() {
        let mut f = fixture();
        let handshake = InitializeResult {
            handlers: Handlers::default(),
            status_bar: vec![status("count", "3")],
            nav_badges: vec![NavBadgeUpdate {
                panel: "board".to_owned(),
                count: Some(2),
                tone: None,
            }],
            ..InitializeResult::default()
        };

        // A resident process handshakes before its activation is published:
        // the values are kept and shown once it loads.
        let early = active_extension(activation("acme.early", "e1"), board_manifest("acme.early"));
        f.store.attached(&early, &handshake);
        activate(&f, early).await;
        let snapshot = f.store.snapshot();
        let extension = extension_of(&snapshot, "acme.early");
        assert_eq!(extension.status_bar[0].text, "3");
        assert!(!extension.status_bar[0].hidden);
        assert_eq!(extension.nav_badges[0].count, 2);

        // A process attached to a loaded activation: numbered deltas.
        let act = activation("acme.board", "a1");
        let active = active_extension(act.clone(), board_manifest("acme.board"));
        activate(&f, active.clone()).await;
        drain(&mut f.events);
        f.store.attached(&active, &handshake);
        let seeded = deltas_of(&drain(&mut f.events));
        assert_eq!(seeded.len(), 2);
        let snapshot = f.store.snapshot();
        let extension = extension_of(&snapshot, "acme.board");
        assert_eq!(extension.status_bar[0].text, "3");
        assert!(!extension.status_bar[0].hidden);
        assert_eq!(extension.nav_badges[0].count, 2);

        // The process is gone: the declared item stays, hidden; the badge
        // is cleared.
        f.store.detached(&act);
        let snapshot = f.store.snapshot();
        let extension = extension_of(&snapshot, "acme.board");
        assert_eq!(extension.status_bar.len(), 1);
        assert_eq!(extension.status_bar[0].id, "count");
        assert!(extension.status_bar[0].hidden);
        assert_eq!(extension.status_bar[0].text, "");
        assert!(extension.nav_badges.iter().all(|badge| badge.count == 0));
        assert_eq!(deltas_of(&drain(&mut f.events)).len(), 2);
    }

    #[tokio::test]
    async fn contributions_panel_request_ensures_running_and_returns_outcome() {
        let f = fixture();
        let lifecycle = FakeLifecycle::with_gate(Arc::clone(&f.gate));
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let runtime = lifecycle.runtime_for(&act);
        runtime.reply(PANEL_REQUEST, json!({ "ok": 1 }));
        let key = PanelKey::new(act.instance.clone(), "board");

        let outcome = f
            .store
            .panel_request(
                lifecycle.as_ref(),
                &key,
                "load".to_owned(),
                Some(json!({ "page": 2 })),
                Some(PanelContext {
                    folder_id: Some("7".to_owned()),
                    conversation_id: None,
                }),
            )
            .await
            .expect("sent");
        assert_eq!(
            outcome,
            CallOutcome::Ok {
                value: json!({ "ok": 1 })
            }
        );
        assert!(lifecycle.calls().iter().any(|call| matches!(
            call,
            LifecycleCall::EnsureRunning { activation } if activation == &act
        )));
        assert_eq!(
            runtime.requests_for(PANEL_REQUEST),
            [json!({
                "panel": "board",
                "name": "load",
                "input": { "page": 2 },
                "context": { "folderId": "7" }
            })]
        );

        runtime.fail(PANEL_REQUEST, ExtError::internal("boom"));
        let outcome = f
            .store
            .panel_request(lifecycle.as_ref(), &key, "load".to_owned(), None, None)
            .await
            .expect("sent");
        match outcome {
            CallOutcome::Error { error } => {
                assert!(error.is(ExtErrorCode::InternalError), "{error:?}");
                assert_eq!(error.message, "boom");
            }
            other => panic!("unexpected {other:?}"),
        }

        let sent = runtime.requests().len();
        let unknown = PanelKey::new(act.instance.clone(), "nope");
        let error = f
            .store
            .panel_request(lifecycle.as_ref(), &unknown, "load".to_owned(), None, None)
            .await
            .expect_err("unknown panel");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");
        let inactive = PanelKey::new(instance("acme.other"), "board");
        let error = f
            .store
            .panel_request(lifecycle.as_ref(), &inactive, "load".to_owned(), None, None)
            .await
            .expect_err("inactive");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");
        assert_eq!(runtime.requests().len(), sent);
    }

    #[tokio::test(start_paused = true)]
    async fn contributions_panel_request_times_out_after_thirty_seconds() {
        let f = fixture();
        let lifecycle = FakeLifecycle::with_gate(Arc::clone(&f.gate));
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        lifecycle.runtime_for(&act).hold(PANEL_REQUEST);
        let key = PanelKey::new(act.instance.clone(), "board");

        let started = tokio::time::Instant::now();
        let outcome = f
            .store
            .panel_request(lifecycle.as_ref(), &key, "load".to_owned(), None, None)
            .await
            .expect("sent");
        match outcome {
            CallOutcome::Error { error } => assert!(error.is(ExtErrorCode::Timeout), "{error:?}"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(started.elapsed() >= Duration::from_secs(30));
        assert!(started.elapsed() < Duration::from_secs(31));
    }

    #[tokio::test]
    async fn contributions_command_invoke_requires_declared_command() {
        let f = fixture();
        let lifecycle = FakeLifecycle::with_gate(Arc::clone(&f.gate));
        let act = activation("acme.board", "a1");
        activate(
            &f,
            active_extension(act.clone(), board_manifest("acme.board")),
        )
        .await;
        let runtime = lifecycle.runtime_for(&act);
        runtime.reply(COMMAND_INVOKE, json!("done"));

        let error = f
            .store
            .command_invoke(lifecycle.as_ref(), &act.instance, "nope".to_owned(), None)
            .await
            .expect_err("undeclared");
        assert!(error.is(ExtErrorCode::NotFound), "{error:?}");
        assert!(runtime.requests().is_empty());

        let outcome = f
            .store
            .command_invoke(
                lifecycle.as_ref(),
                &act.instance,
                "sync".to_owned(),
                Some(json!({ "full": true })),
            )
            .await
            .expect("sent");
        assert_eq!(
            outcome,
            CallOutcome::Ok {
                value: json!("done")
            }
        );
        assert_eq!(
            runtime.requests_for(COMMAND_INVOKE),
            [json!({ "id": "sync", "args": { "full": true } })]
        );
    }

    #[tokio::test]
    async fn contributions_changed_event_is_only_a_refetch_signal() {
        let mut f = fixture();
        let id = instance("acme.board");
        activate(
            &f,
            active_extension(activation("acme.board", "a1"), board_manifest("acme.board")),
        )
        .await;
        drain(&mut f.events);

        // Reloaded with another manifest: one more command.
        let next = manifest(
            "acme.board",
            json!({ "commands": [
                { "id": "sync", "title": { "en": "Sync" } },
                { "id": "export", "title": { "en": "Export" } }
            ] }),
        );
        drop(
            f.gate
                .revoke(&id, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        activate(&f, active_extension(activation("acme.board", "a2"), next)).await;

        let events = drain(&mut f.events);
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0].channel, CONTRIBUTIONS_DELTA_EVENT);
        assert_eq!(events[1].channel, CONTRIBUTIONS_CHANGED_EVENT);
        let delta = deltas_of(&events).remove(0);
        assert!(matches!(
            delta.change,
            DeltaChange::Activation {
                change: ActivationChange::Reloaded,
                ..
            }
        ));
        let changed: ContributionsChanged =
            serde_json::from_value((*events[1].payload).clone()).expect("changed payload");
        assert_eq!(changed.generation, f.store.generation());
        assert_eq!(changed.seq, delta.seq);
        // Nothing but the generation and seq: the contributions come with
        // the snapshot the client fetches.
        assert_eq!(
            *events[1].payload,
            json!({ "generation": f.store.generation(), "seq": delta.seq })
        );
        let snapshot = f.store.snapshot();
        assert!(snapshot.seq >= changed.seq);
        let commands: Vec<&str> = extension_of(&snapshot, "acme.board")
            .commands
            .iter()
            .map(|command| command.id.as_str())
            .collect();
        assert_eq!(commands, ["sync", "export"]);
    }
}
