//! The revocation gate: makes "this extension was just disabled" a hard edge
//! instead of a race (plan §7.1 "结果作废", §7.7 "写入和撤销的交接", §10.3
//! "运行期状态切换", §11.4.1).
//!
//! The gate knows, per extension instance, which activation is current. Work
//! that only makes sense while some activations are current — using a hook
//! result, committing a contribution, queueing a tool call, spawning an MCP
//! server or an extension agent, marking a request frame "started writing",
//! starting a process on demand — goes through [`RevocationGate::commit`]:
//!
//! 1. under the gate's read lock, check that every activation in `deps` is
//!    current;
//! 2. still under it, run `effect` (synchronous, no waiting on I/O);
//! 3. still under it, register an in-flight item under each of `deps`.
//!
//! Revoking ([`RevocationGate::revoke`]) takes the write lock, so it happens
//! either entirely before a commit's critical section (the commit then fails
//! and its effect never runs) or entirely after it (the item is registered
//! and the revocation finds it). With the write lock released, the revocation
//! cancels every item it found and [`Revocation::drain`] waits for each of
//! them to end — that is, for its [`InFlightGuard`] to be dropped. Nothing
//! waits while holding the gate.
//!
//! # Rules for callers
//!
//! - `effect` runs under the read lock: no `.await` (it is a plain closure),
//!   no blocking I/O, no waiting on another task, and **no call into the gate
//!   itself** (not even [`RevocationGate::is_valid`]): a nested read lock can
//!   deadlock against a waiting writer. Spawning a process is fine.
//! - An `effect` may briefly take a synchronous lock of its own (a queue, a
//!   responder slot). The gate therefore comes first in the lock order: never
//!   call [`RevocationGate::revoke`], [`RevocationGate::publish`] or
//!   [`RevocationGate::commit`] while holding a lock that some effect takes.
//! - Whoever revokes must not be what keeps an item alive: an item whose
//!   guard is only dropped by the revoking task after `drain` returns never
//!   ends. Let a separate task (watching [`InFlightGuard::cancelled`]) wind
//!   the work down — e.g. the task supervising a spawned process.
//! - Hold the returned [`InFlightGuard`] for as long as the work it stands for
//!   is in flight, watch [`InFlightGuard::cancelled`], and when cancelled wind
//!   the work down promptly and drop the guard: revocation waits for it. Drop
//!   it at once (or use [`Committed::into_value`]) when the effect is the
//!   whole job.
//! - Bound the wait on [`Revocation::drain`] yourself (for example with
//!   `tokio::time::timeout`) when a holder might not cooperate; the activation
//!   is already revoked when `revoke` returns, so giving up the wait is safe.
//!
//! One activation per instance is current at a time.
//! [`RevocationGate::publish`] makes a new one current, with a check that
//! runs atomically with the publication (the lifecycle coordinator checks
//! the installer's switch token there).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use tokio_util::sync::CancellationToken;

use crate::error::ExtError;
use crate::ids::{ActivationId, ActivationRef, InstanceId};

// ---------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------

/// Which activation a revocation expects to find (plan §11.4.1: "撤销要指明
/// 期望的旧激活 id，对不上就不撤销").
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExpectedActivation {
    /// Whatever is current. Revoking an instance with no current activation
    /// is then a successful no-op. For stopping (disable, uninstall, unlink)
    /// after the switch token has been revoked.
    Current,
    /// Exactly this one; anything else (another activation, or none) fails
    /// with [`RevokeError::NotCurrent`] and revokes nothing.
    Exactly(ActivationId),
}

impl From<ActivationId> for ExpectedActivation {
    fn from(activation: ActivationId) -> Self {
        ExpectedActivation::Exactly(activation)
    }
}

/// What an in-flight item is, for logs, diagnostics and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InFlightKind {
    /// A hook result being used (X1, X2).
    HookResult,
    /// A contribution committed: panel state, status bar, nav badge (U2).
    Contribution,
    /// A model tool call queued to the extension (P2).
    ToolCall,
    /// An extension MCP server spawned by Codeg (P1).
    McpServer,
    /// An extension agent process spawned, or being prepared (P3).
    AgentProcess,
    /// A host → extension request frame marked "started writing" (R2).
    FrameWrite,
    /// An extension process started on demand (R1).
    ProcessSpawn,
    /// Anything else.
    Other(&'static str),
}

impl InFlightKind {
    /// A short name for logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            InFlightKind::HookResult => "hook-result",
            InFlightKind::Contribution => "contribution",
            InFlightKind::ToolCall => "tool-call",
            InFlightKind::McpServer => "mcp-server",
            InFlightKind::AgentProcess => "agent-process",
            InFlightKind::FrameWrite => "frame-write",
            InFlightKind::ProcessSpawn => "process-spawn",
            InFlightKind::Other(name) => name,
        }
    }
}

impl fmt::Display for InFlightKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Identifies one in-flight item within one gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InFlightId(u64);

impl InFlightId {
    /// The number.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for InFlightId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why [`RevocationGate::commit`] did not commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitError<E> {
    /// A dependency is not current (revoked, replaced, or never published).
    /// The effect did not run; nothing was registered.
    Revoked {
        /// The first dependency found not current.
        activation: ActivationRef,
    },
    /// The effect ran and failed; nothing was registered.
    Effect(E),
}

impl<E> CommitError<E> {
    /// Whether a dependency was not current.
    pub fn is_revoked(&self) -> bool {
        matches!(self, CommitError::Revoked { .. })
    }

    /// The dependency that was not current, if that is why.
    pub fn revoked_activation(&self) -> Option<&ActivationRef> {
        match self {
            CommitError::Revoked { activation } => Some(activation),
            CommitError::Effect(_) => None,
        }
    }

    /// The effect's error, if that is why.
    pub fn into_effect_error(self) -> Option<E> {
        match self {
            CommitError::Effect(error) => Some(error),
            CommitError::Revoked { .. } => None,
        }
    }

    /// Maps the effect's error.
    pub fn map_effect<F>(self, map: impl FnOnce(E) -> F) -> CommitError<F> {
        match self {
            CommitError::Revoked { activation } => CommitError::Revoked { activation },
            CommitError::Effect(error) => CommitError::Effect(map(error)),
        }
    }
}

impl<E: fmt::Display> fmt::Display for CommitError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommitError::Revoked { activation } => {
                write!(f, "extension activation {activation} is no longer active")
            }
            CommitError::Effect(error) => error.fmt(f),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for CommitError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CommitError::Revoked { .. } => None,
            CommitError::Effect(error) => Some(error),
        }
    }
}

impl<E: Into<ExtError>> From<CommitError<E>> for ExtError {
    /// A revoked dependency is `unavailable` ("the extension was disabled");
    /// an effect error converts as itself.
    fn from(error: CommitError<E>) -> Self {
        match error {
            CommitError::Revoked { activation } => ExtError::unavailable(format!(
                "extension {} was disabled or reloaded (activation {} is no longer active)",
                activation.instance, activation.activation
            )),
            CommitError::Effect(error) => error.into(),
        }
    }
}

/// Why [`RevocationGate::publish`] did not publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishError<E> {
    /// The instance already has a current activation; revoke it first.
    AlreadyActive {
        /// The instance.
        instance: InstanceId,
        /// Its current activation.
        current: ActivationId,
    },
    /// The check refused (e.g. the switch token was revoked meanwhile).
    Rejected(E),
}

impl<E: fmt::Display> fmt::Display for PublishError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PublishError::AlreadyActive { instance, current } => {
                write!(
                    f,
                    "extension {instance} is already active (activation {current})"
                )
            }
            PublishError::Rejected(error) => error.fmt(f),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for PublishError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PublishError::AlreadyActive { .. } => None,
            PublishError::Rejected(error) => Some(error),
        }
    }
}

impl<E: Into<ExtError>> From<PublishError<E>> for ExtError {
    /// `AlreadyActive` is a `conflict`; a rejection converts as itself.
    fn from(error: PublishError<E>) -> Self {
        match error {
            PublishError::AlreadyActive { instance, current } => ExtError::conflict(format!(
                "extension {instance} is already active (activation {current})"
            )),
            PublishError::Rejected(error) => error.into(),
        }
    }
}

/// Why [`RevocationGate::revoke`] did not revoke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeError {
    /// The expected activation is not the current one; nothing was revoked.
    NotCurrent {
        /// The instance.
        instance: InstanceId,
        /// The activation the caller expected.
        expected: ActivationId,
        /// The activation that is current, if any.
        current: Option<ActivationId>,
    },
}

impl fmt::Display for RevokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RevokeError::NotCurrent {
                instance,
                expected,
                current: Some(current),
            } => write!(
                f,
                "extension {instance}: expected activation {expected}, but {current} is current"
            ),
            RevokeError::NotCurrent {
                instance,
                expected,
                current: None,
            } => write!(
                f,
                "extension {instance}: expected activation {expected}, but none is current"
            ),
        }
    }
}

impl std::error::Error for RevokeError {}

impl From<RevokeError> for ExtError {
    /// A `conflict`: somebody else changed the activation first.
    fn from(error: RevokeError) -> Self {
        ExtError::conflict(error.to_string())
    }
}

// ---------------------------------------------------------------------------
// The gate
// ---------------------------------------------------------------------------

struct Entry {
    id: InFlightId,
    kind: InFlightKind,
    deps: Vec<ActivationRef>,
    cancel: CancellationToken,
    finished: CancellationToken,
}

#[derive(Default)]
struct Registry {
    entries: HashMap<InFlightId, Arc<Entry>>,
    by_activation: HashMap<ActivationRef, HashSet<InFlightId>>,
}

impl Registry {
    fn insert(&mut self, entry: Arc<Entry>) {
        for dep in &entry.deps {
            self.by_activation
                .entry(dep.clone())
                .or_default()
                .insert(entry.id);
        }
        self.entries.insert(entry.id, entry);
    }

    fn remove(&mut self, id: InFlightId) {
        let Some(entry) = self.entries.remove(&id) else {
            return;
        };
        for dep in &entry.deps {
            let now_empty = match self.by_activation.get_mut(dep) {
                Some(ids) => {
                    ids.remove(&id);
                    ids.is_empty()
                }
                None => false,
            };
            if now_empty {
                self.by_activation.remove(dep);
            }
        }
    }

    /// Detaches every item registered under `activation` from it. The items
    /// stay registered (under their other dependencies too) until their
    /// guards drop, so a revocation of another dependency still finds them.
    fn take_activation(&mut self, activation: &ActivationRef) -> Vec<Arc<Entry>> {
        let Some(ids) = self.by_activation.remove(activation) else {
            return Vec::new();
        };
        let mut taken: Vec<Arc<Entry>> = ids
            .into_iter()
            .filter_map(|id| self.entries.get(&id).cloned())
            .collect();
        taken.sort_by_key(|entry| entry.id);
        taken
    }

    fn count(&self, activation: &ActivationRef) -> usize {
        self.by_activation.get(activation).map_or(0, HashSet::len)
    }

    fn count_except(&self, activation: &ActivationRef, kinds: &[InFlightKind]) -> usize {
        self.by_activation.get(activation).map_or(0, |ids| {
            ids.iter()
                .filter(|id| {
                    self.entries
                        .get(id)
                        .is_some_and(|entry| !kinds.contains(&entry.kind))
                })
                .count()
        })
    }
}

struct GateInner {
    /// The current activation of each instance. Commits read it, revocations
    /// and publications write it.
    current: RwLock<HashMap<InstanceId, ActivationId>>,
    /// In-flight items. Always taken after `current` when both are needed;
    /// guards take it alone.
    registry: Mutex<Registry>,
    next_id: AtomicU64,
}

impl GateInner {
    // The locks guard plain maps that every critical section leaves
    // consistent, so a poisoned lock (a panic inside an `effect`) is
    // recovered rather than propagated.

    fn read_current(&self) -> RwLockReadGuard<'_, HashMap<InstanceId, ActivationId>> {
        self.current.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_current(&self) -> RwLockWriteGuard<'_, HashMap<InstanceId, ActivationId>> {
        self.current.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The revocation gate. One per host, shared as `Arc<RevocationGate>`; see
/// the module documentation for the protocol and the rules.
pub struct RevocationGate {
    inner: Arc<GateInner>,
}

impl Default for RevocationGate {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for RevocationGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let current = self.inner.read_current().len();
        f.debug_struct("RevocationGate")
            .field("current_activations", &current)
            .finish_non_exhaustive()
    }
}

impl RevocationGate {
    /// An empty gate: no instance has a current activation.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(GateInner {
                current: RwLock::new(HashMap::new()),
                registry: Mutex::new(Registry::default()),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    /// Makes `activation` the current activation of its instance.
    ///
    /// Under the write lock: fails with [`PublishError::AlreadyActive`] when
    /// the instance already has one (revoke it first), then runs `check` and
    /// publishes only if it passes. The lifecycle coordinator passes the
    /// switch token's check here, so a token revoked before this point can
    /// never publish, and a stop that revokes the token and then revokes
    /// [`ExpectedActivation::Current`] always catches a publication that
    /// slipped in before it. `check` must be quick and must not call the gate.
    pub fn publish<E>(
        &self,
        activation: ActivationRef,
        check: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), PublishError<E>> {
        let mut current = self.inner.write_current();
        if let Some(existing) = current.get(&activation.instance) {
            return Err(PublishError::AlreadyActive {
                instance: activation.instance,
                current: existing.clone(),
            });
        }
        check().map_err(PublishError::Rejected)?;
        current.insert(activation.instance, activation.activation);
        Ok(())
    }

    /// Whether `activation` is the current activation of its instance.
    ///
    /// A snapshot: it can change right after. To act on it, use
    /// [`RevocationGate::commit`]. Never call it inside an `effect`.
    pub fn is_valid(&self, activation: &ActivationRef) -> bool {
        self.inner.read_current().get(&activation.instance) == Some(&activation.activation)
    }

    /// The current activation of `instance`, if any (a snapshot).
    pub fn current(&self, instance: &InstanceId) -> Option<ActivationId> {
        self.inner.read_current().get(instance).cloned()
    }

    /// Checks `deps`, runs `effect` and registers an in-flight item, all in
    /// one critical section under the read lock (see the module docs).
    ///
    /// - Any dependency not current: returns [`CommitError::Revoked`]; the
    ///   effect does not run.
    /// - The effect fails: returns [`CommitError::Effect`]; nothing is
    ///   registered.
    /// - Otherwise: returns the effect's value and the item's guard. The item
    ///   is registered under every dependency (none when `deps` is empty, in
    ///   which case the commit always succeeds and the guard is inert).
    ///
    /// `effect` gets the item's [`InFlight`] ticket, whose cancellation token
    /// fires when a dependency is revoked; hand it to whatever must stop then.
    pub fn commit<T, E>(
        &self,
        deps: &[ActivationRef],
        kind: InFlightKind,
        effect: impl FnOnce(&InFlight) -> Result<T, E>,
    ) -> Result<Committed<T>, CommitError<E>> {
        let current = self.inner.read_current();
        for dep in deps {
            if current.get(&dep.instance) != Some(&dep.activation) {
                return Err(CommitError::Revoked {
                    activation: dep.clone(),
                });
            }
        }
        let ticket = InFlight {
            id: InFlightId(self.inner.next_id.fetch_add(1, Ordering::Relaxed)),
            kind,
            cancel: CancellationToken::new(),
        };
        let value = effect(&ticket).map_err(CommitError::Effect)?;
        let mut unique_deps = deps.to_vec();
        unique_deps.sort();
        unique_deps.dedup();
        let entry = Arc::new(Entry {
            id: ticket.id,
            kind,
            deps: unique_deps,
            cancel: ticket.cancel,
            finished: CancellationToken::new(),
        });
        if !entry.deps.is_empty() {
            self.inner.registry().insert(Arc::clone(&entry));
        }
        drop(current);
        Ok(Committed {
            value,
            guard: InFlightGuard {
                inner: Arc::clone(&self.inner),
                entry,
            },
        })
    }

    /// Revokes the current activation of `instance`, if it is `expected`.
    ///
    /// Under the write lock: checks the expectation, marks the activation not
    /// current, and detaches every in-flight item registered under it. Then,
    /// with the lock released, cancels those items. Returns them as a
    /// [`Revocation`] to [`Revocation::drain`].
    ///
    /// When this returns `Ok`, the activation is no longer current: every
    /// later commit depending on it fails. Waits only for the lock (commits'
    /// critical sections are short).
    pub fn revoke(
        &self,
        instance: &InstanceId,
        expected: &ExpectedActivation,
    ) -> Result<Revocation, RevokeError> {
        let (revoked, entries) = {
            let mut current = self.inner.write_current();
            let found = match (current.get(instance), expected) {
                (None, ExpectedActivation::Current) => {
                    return Ok(Revocation {
                        revoked: None,
                        entries: Vec::new(),
                    });
                }
                (None, ExpectedActivation::Exactly(want)) => {
                    return Err(RevokeError::NotCurrent {
                        instance: instance.clone(),
                        expected: want.clone(),
                        current: None,
                    });
                }
                (Some(found), ExpectedActivation::Exactly(want)) if found != want => {
                    return Err(RevokeError::NotCurrent {
                        instance: instance.clone(),
                        expected: want.clone(),
                        current: Some(found.clone()),
                    });
                }
                (Some(found), _) => found.clone(),
            };
            current.remove(instance);
            let revoked = ActivationRef::new(instance.clone(), found);
            let entries = self.inner.registry().take_activation(&revoked);
            (revoked, entries)
        };
        for entry in &entries {
            entry.cancel.cancel();
        }
        Ok(Revocation {
            revoked: Some(revoked),
            entries,
        })
    }

    /// [`RevocationGate::revoke`], then [`Revocation::drain`]: returns once
    /// every in-flight item of the revoked activation has ended. Holds no
    /// lock while waiting.
    pub async fn revoke_and_drain(
        &self,
        instance: &InstanceId,
        expected: &ExpectedActivation,
    ) -> Result<DrainReport, RevokeError> {
        let revocation = self.revoke(instance, expected)?;
        Ok(revocation.drain().await)
    }

    /// How many in-flight items are registered under `activation` (for
    /// diagnostics and tests).
    pub fn in_flight(&self, activation: &ActivationRef) -> usize {
        self.inner.registry().count(activation)
    }

    /// [`RevocationGate::in_flight`], not counting items of `kinds`.
    pub fn in_flight_except(&self, activation: &ActivationRef, kinds: &[InFlightKind]) -> usize {
        self.inner.registry().count_except(activation, kinds)
    }
}

// ---------------------------------------------------------------------------
// Tickets, guards, revocations
// ---------------------------------------------------------------------------

/// The in-flight item a commit is creating, as `effect` sees it.
#[derive(Debug)]
pub struct InFlight {
    id: InFlightId,
    kind: InFlightKind,
    cancel: CancellationToken,
}

impl InFlight {
    /// The item's id.
    pub fn id(&self) -> InFlightId {
        self.id
    }

    /// The item's kind.
    pub fn kind(&self) -> InFlightKind {
        self.kind
    }

    /// Fires when one of the commit's dependencies is revoked. Clone it into
    /// whatever the effect sets up that must stop then.
    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancel
    }
}

/// A successful commit: the effect's value and the guard of the in-flight
/// item it registered.
#[must_use = "dropping `guard` ends the in-flight item; use `into_value` when the effect is the whole job"]
#[derive(Debug)]
pub struct Committed<T> {
    /// What the effect returned.
    pub value: T,
    /// The registered item; keep it while the work is in flight.
    pub guard: InFlightGuard,
}

impl<T> Committed<T> {
    /// The value and the guard.
    pub fn into_parts(self) -> (T, InFlightGuard) {
        (self.value, self.guard)
    }

    /// The value; the item ends at once (the effect was the whole job).
    pub fn into_value(self) -> T {
        self.value
    }
}

/// Holds one in-flight item registered by [`RevocationGate::commit`].
/// Dropping it ends the item: it is deregistered, and a revocation draining
/// it stops waiting for it.
#[must_use = "dropping the guard ends the in-flight item at once"]
pub struct InFlightGuard {
    inner: Arc<GateInner>,
    entry: Arc<Entry>,
}

impl InFlightGuard {
    /// The item's id.
    pub fn id(&self) -> InFlightId {
        self.entry.id
    }

    /// The item's kind.
    pub fn kind(&self) -> InFlightKind {
        self.entry.kind
    }

    /// Whether a dependency has been revoked.
    pub fn is_cancelled(&self) -> bool {
        self.entry.cancel.is_cancelled()
    }

    /// The token that fires when a dependency is revoked.
    pub fn cancellation(&self) -> &CancellationToken {
        &self.entry.cancel
    }

    /// Completes when a dependency is revoked (at once if one already was).
    /// Cancel safe.
    pub async fn cancelled(&self) {
        self.entry.cancel.cancelled().await;
    }

    /// Ends the item (the same as dropping the guard).
    pub fn finish(self) {}
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.entry.deps.is_empty() {
            self.inner.registry().remove(self.entry.id);
        }
        self.entry.finished.cancel();
    }
}

impl fmt::Debug for InFlightGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InFlightGuard")
            .field("id", &self.entry.id)
            .field("kind", &self.entry.kind)
            .field("cancelled", &self.entry.cancel.is_cancelled())
            .finish()
    }
}

/// A revocation that has happened: the activation is no longer current and
/// its in-flight items have been cancelled. [`Revocation::drain`] waits for
/// them to end.
#[must_use = "a revocation's items may still be running; `drain` waits for them"]
pub struct Revocation {
    revoked: Option<ActivationRef>,
    entries: Vec<Arc<Entry>>,
}

impl Revocation {
    /// The activation that was revoked; `None` when nothing was current (and
    /// [`ExpectedActivation::Current`] was asked for).
    pub fn activation(&self) -> Option<&ActivationRef> {
        self.revoked.as_ref()
    }

    /// How many in-flight items were cancelled.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no item was in flight.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The kinds of the cancelled items, in registration order.
    pub fn kinds(&self) -> Vec<InFlightKind> {
        self.entries.iter().map(|entry| entry.kind).collect()
    }

    /// Waits until every cancelled item has ended (its guard dropped). Holds
    /// no lock. Cancel safe: dropping the future stops waiting, nothing else.
    pub async fn drain(self) -> DrainReport {
        for entry in &self.entries {
            entry.finished.cancelled().await;
        }
        DrainReport {
            revoked: self.revoked,
            drained: self.entries.len(),
            kinds: self.entries.iter().map(|entry| entry.kind).collect(),
        }
    }
}

impl fmt::Debug for Revocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Revocation")
            .field("revoked", &self.revoked)
            .field("items", &self.kinds())
            .finish()
    }
}

/// What a drained revocation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainReport {
    /// The activation that was revoked; `None` when nothing was current.
    pub revoked: Option<ActivationRef>,
    /// How many in-flight items were cancelled and have ended.
    pub drained: usize,
    /// Their kinds, in registration order.
    pub kinds: Vec<InFlightKind>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ExtensionId;

    fn instance(id: &str) -> InstanceId {
        let ext: ExtensionId = id.parse().expect("valid extension id");
        InstanceId::installed(ext)
    }

    fn activation(id: &str, act: &str) -> ActivationRef {
        ActivationRef::new(
            instance(id),
            ActivationId::new(act).expect("valid activation id"),
        )
    }

    fn published(gate: &RevocationGate, reference: &ActivationRef) {
        gate.publish(reference.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
    }

    #[test]
    fn gate_publish_and_query() {
        let gate = RevocationGate::new();
        let a1 = activation("acme.board", "a1");
        assert!(!gate.is_valid(&a1));
        published(&gate, &a1);
        assert!(gate.is_valid(&a1));
        assert_eq!(gate.current(&a1.instance), Some(a1.activation.clone()));
        assert!(!gate.is_valid(&activation("acme.board", "a2")));
        assert!(!gate.is_valid(&ActivationRef::new(
            InstanceId::dev("acme.board".parse().expect("valid id")),
            a1.activation.clone(),
        )));
    }

    #[test]
    fn gate_publish_refuses_a_second_current_activation() {
        let gate = RevocationGate::new();
        let a1 = activation("acme.board", "a1");
        published(&gate, &a1);
        let error = gate
            .publish(activation("acme.board", "a2"), || Ok::<(), ExtError>(()))
            .expect_err("already active");
        assert_eq!(
            error,
            PublishError::AlreadyActive {
                instance: a1.instance.clone(),
                current: a1.activation.clone(),
            }
        );
        assert!(gate.is_valid(&a1));
    }

    #[test]
    fn gate_publish_runs_the_check_and_publishes_only_if_it_passes() {
        let gate = RevocationGate::new();
        let a1 = activation("acme.board", "a1");
        let error = gate
            .publish(a1.clone(), || {
                Err(ExtError::conflict("switch token revoked"))
            })
            .expect_err("rejected");
        assert!(matches!(error, PublishError::Rejected(_)));
        assert!(!gate.is_valid(&a1));
        let ext: ExtError = error.into();
        assert!(ext.is(crate::error::ExtErrorCode::Conflict));
    }

    #[test]
    fn gate_commit_registers_under_each_dependency_until_the_guard_drops() {
        let gate = RevocationGate::new();
        let a = activation("acme.a", "1");
        let b = activation("acme.b", "1");
        published(&gate, &a);
        published(&gate, &b);

        let committed = gate
            .commit(
                &[a.clone(), b.clone(), a.clone()],
                InFlightKind::HookResult,
                |ticket| {
                    assert_eq!(ticket.kind(), InFlightKind::HookResult);
                    assert!(!ticket.cancellation().is_cancelled());
                    Ok::<_, ExtError>(42)
                },
            )
            .expect("commit");
        assert_eq!(committed.value, 42);
        assert_eq!(gate.in_flight(&a), 1);
        assert_eq!(gate.in_flight(&b), 1);
        drop(committed);
        assert_eq!(gate.in_flight(&a), 0);
        assert_eq!(gate.in_flight(&b), 0);
    }

    #[test]
    fn gate_in_flight_except_leaves_out_the_given_kinds() {
        let gate = RevocationGate::new();
        let a = activation("acme.a", "1");
        published(&gate, &a);
        let commit = |kind| {
            gate.commit(std::slice::from_ref(&a), kind, |_| Ok::<_, ExtError>(()))
                .expect("commit")
        };
        let _spawn = commit(InFlightKind::ProcessSpawn);
        let _server = commit(InFlightKind::McpServer);
        let _agent = commit(InFlightKind::AgentProcess);
        assert_eq!(gate.in_flight(&a), 3);
        let held_apart = [InFlightKind::McpServer, InFlightKind::AgentProcess];
        assert_eq!(gate.in_flight_except(&a, &held_apart), 1);
        let call = commit(InFlightKind::ToolCall);
        assert_eq!(gate.in_flight_except(&a, &held_apart), 2);
        drop(call);
        assert_eq!(gate.in_flight_except(&a, &held_apart), 1);
    }

    #[test]
    fn gate_commit_with_no_dependencies_always_runs() {
        let gate = RevocationGate::new();
        let value = gate
            .commit(&[], InFlightKind::Other("test"), |_| {
                Ok::<_, ExtError>("ran")
            })
            .expect("commit")
            .into_value();
        assert_eq!(value, "ran");
    }

    #[test]
    fn gate_effect_error_registers_nothing() {
        let gate = RevocationGate::new();
        let a = activation("acme.a", "1");
        published(&gate, &a);
        let error = gate
            .commit(std::slice::from_ref(&a), InFlightKind::ToolCall, |_| {
                Err::<(), _>(ExtError::rate_limited("queue full"))
            })
            .expect_err("effect fails");
        assert!(!error.is_revoked());
        assert_eq!(gate.in_flight(&a), 0);
        let ext: ExtError = error.into();
        assert!(ext.is(crate::error::ExtErrorCode::RateLimited));
    }

    #[test]
    fn gate_revoke_with_current_on_an_idle_instance_is_a_no_op() {
        let gate = RevocationGate::new();
        let revocation = gate
            .revoke(&instance("acme.a"), &ExpectedActivation::Current)
            .expect("nothing to revoke");
        assert_eq!(revocation.activation(), None);
        assert!(revocation.is_empty());
    }

    #[test]
    fn gate_errors_convert_to_ext_errors() {
        let revoked: CommitError<ExtError> = CommitError::Revoked {
            activation: activation("acme.a", "1"),
        };
        assert!(revoked.is_revoked());
        assert!(revoked.to_string().contains("acme.a@1"));
        let ext: ExtError = revoked.into();
        assert!(ext.is(crate::error::ExtErrorCode::Unavailable));

        let not_current = RevokeError::NotCurrent {
            instance: instance("acme.a"),
            expected: ActivationId::new("1").expect("valid"),
            current: None,
        };
        let ext: ExtError = not_current.into();
        assert!(ext.is(crate::error::ExtErrorCode::Conflict));
    }
}
