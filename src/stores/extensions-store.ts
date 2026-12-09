"use client"

/**
 * The extensions' contributions in this window (plan §8.1). U2 implements it;
 * the skeleton fixes its state, actions and selectors so U3, U5, U6 and FR
 * build against them.
 *
 * - Fetched only while the "Experimental: Extensions" switch is on: off, the
 *   store holds nothing and sends nothing.
 * - Snapshot + seq-numbered deltas: a delta at or below the applied seq is
 *   dropped; a gap (seq not the next one) drops the batch and refetches.
 *   `extensions://changed` only means "refetch".
 * - The activation table (instance → its current activation, or none) is the
 *   snapshot's, then moved by the `activation` deltas in seq order. A panel,
 *   status-bar or nav-badge delta whose activation does not match the table
 *   at its seq is dropped.
 * - Each snapshot fetch takes a request number from a module counter (never
 *   reset); an answer whose number is not the state's `request` any more is
 *   dropped, success or failure. Switching backends resets the state, which
 *   voids every request in flight.
 * - Only this store keeps contributions; components read it with selectors
 *   and never cache them.
 */

import { useLocale } from "next-intl"
import { useEffect } from "react"
import { create } from "zustand"

import { toErrorMessage } from "@/lib/app-error"
import {
  getContributionDeltas,
  getContributions,
  onContributionDelta,
  onContributionsChanged,
  onExperimentalSettingsChanged,
  setExtensionsShownLocale,
} from "@/lib/extensions/api"
import {
  extErrorOf,
  isExtensionsDisabledError,
  isExtensionsUnsupportedError,
} from "@/lib/extensions/errors"
import {
  primeExtensionsEnabled,
  useExtensionsEnabled,
} from "@/lib/extensions/experimental"
import {
  extensionIdOf,
  formatExtensionKey,
  isDevInstance,
  parsePanelKey,
} from "@/lib/extensions/ids"
import type {
  ActivationId,
  AutomationTemplateContribution,
  CommandContribution,
  ContributionDelta,
  ContributionDeltas,
  ContributionSnapshot,
  ContributionsChanged,
  ExtensionContributions,
  InstanceId,
  NavBadge,
  PanelKey,
  PanelPlacement,
  PanelView,
  QuickMessageContribution,
  StatusBarItem,
  TerminalThemeContribution,
  ThemeContribution,
} from "@/lib/extensions/types.gen"
import { onTransportReconnect } from "@/lib/platform"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

/** Where the store is in reading the backend. */
export type ExtensionsPhase =
  /** The switch is off (or not read yet): nothing held, nothing sent. */
  | "off"
  /** On, nothing read yet. */
  | "idle"
  /** A snapshot read is in flight (a previous one may still be shown). */
  | "loading"
  /** A snapshot is applied. */
  | "ready"
  /** The last read failed; `loadError` says why. */
  | "error"
  /** The backend has no extension commands (an older codeg-server). */
  | "unsupported"

export interface ExtensionsState {
  /** Mirror of the experimental switch, set by the sync hook. */
  enabled: boolean
  phase: ExtensionsPhase
  /** The backend generation of the applied snapshot. */
  generation: string | null
  /** The last seq applied (snapshot or delta). */
  seq: number
  /** The activation table at `seq`: `null` = no current activation. */
  activations: ReadonlyMap<InstanceId, ActivationId | null>
  /** Contributions by instance, deltas folded in. A new Map per change. */
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
  /** The last read's failure, cleared by the next success. */
  loadError: string | null
  /** The request number of the snapshot read the state waits for (0: none). */
  request: number
  /** The extension page the `extension` route shows (plan deltas D44):
   *  in memory only, set before switching to the route. */
  pageTarget: PanelKey | null

  /** Follow the switch: on starts reading, off clears everything and voids
   *  requests in flight. */
  setEnabled: (enabled: boolean) => void
  /** Read the snapshot (with a new request number) and apply it. */
  fetchSnapshot: () => Promise<void>
  /** `extensions://changed`: refetch unless the state is already at or past
   *  that generation and seq. */
  handleChanged: (signal: ContributionsChanged) => void
  /** One `extensions://delta`: apply in order, drop stale, refetch on a gap
   *  or a generation change. */
  applyDelta: (delta: ContributionDelta) => void
  /** A batch of deltas (`extensions_contribution_deltas`): applied in seq
   *  order; `complete: false` refetches the snapshot. */
  applyDeltas: (batch: ContributionDeltas) => void
  /** After a snapshot: replay the backend's buffered deltas after `seq`. */
  catchUp: () => Promise<void>
  /** Open an extension page: remember it for the `extension` route. */
  openPage: (key: PanelKey) => void
  /** Forget the extension page target (the route was left). */
  closePage: () => void
}

/** The pristine state: what a window without extensions holds. */
function initialState(): Pick<
  ExtensionsState,
  | "enabled"
  | "phase"
  | "generation"
  | "seq"
  | "activations"
  | "extensions"
  | "loadError"
  | "request"
  | "pageTarget"
> {
  return {
    enabled: false,
    phase: "off",
    generation: null,
    seq: 0,
    activations: new Map(),
    extensions: new Map(),
    loadError: null,
    request: 0,
    pageTarget: null,
  }
}

// ---------------------------------------------------------------------------
// Request bookkeeping (module level: never in the state, so a request does
// not re-render subscribers; `resetExtensionsStore` voids what is in flight)
// ---------------------------------------------------------------------------

/** One counter for every read (snapshots and catch-ups). Never reset: after a
 *  reset a new read must not reuse the number of one still in flight. */
let lastRequest = 0
const newRequest = (): number => ++lastRequest

/** The snapshot the contributions were last read from. A changed signal at
 *  or before it is already shown; one after it is not, even when the
 *  activation delta of the same seq was applied (that delta carries no
 *  contributions). */
let shownSnapshot: { generation: string; seq: number } | null = null
/** The newest changed signal that arrived while a snapshot read was in
 *  flight: when the read answers from before it, read again. */
let pendingChanged: ContributionsChanged | null = null
/** The catch-up read in flight (0: none). */
let catchUpRequest = 0
/** A gap was seen while the catch-up was in flight: catch up once more. */
let catchUpAgain = false
/** A snapshot read voided a catch-up in flight and no catch-up has started
 *  since: a snapshot read that fails still owes it (kept across reads that
 *  supersede each other). */
let catchUpOwed = false
/** The deltas heard while the snapshot read in flight was sent: its answer
 *  may predate some of them (and the state may already show them), so they
 *  are folded onto it before it is shown. */
let heldDeltas: ContributionDelta[] = []
/** Enough for any read's round trip; past it the answer is checked against
 *  the state and read again if it falls short. */
const MAX_HELD_DELTAS = 2048
/** Delta reads in a row whose buffer no longer reached this window's seq. */
let rolloverStreak = 0
/** A spaced-out snapshot read waiting to go (see {@link recover}). */
let recoveryTimer: ReturnType<typeof setTimeout> | null = null
const RECOVERY_FIRST_DELAY_MS = 1000
const RECOVERY_MAX_DELAY_MS = 30_000
/** Bumped by every experimental-settings broadcast heard while the sync is
 *  on (never reset): a "not enabled" answer to a read sent before one may
 *  predate the switch being turned on again. */
let switchEpoch = 0

function cancelRecovery(): void {
  if (recoveryTimer !== null) clearTimeout(recoveryTimer)
  recoveryTimer = null
}

function forgetRequests(): void {
  shownSnapshot = null
  pendingChanged = null
  catchUpRequest = 0
  catchUpAgain = false
  catchUpOwed = false
  heldDeltas = []
  rolloverStreak = 0
  cancelRecovery()
}

/** The sync stopped (unmounted): with its listeners gone, an answer still
 *  in flight could no longer be told apart from a newer broadcast or delta,
 *  so every read is void; the next mount reads again. */
function voidReads(): void {
  pendingChanged = null
  catchUpRequest = 0
  catchUpAgain = false
  catchUpOwed = false
  heldDeltas = []
  cancelRecovery()
  const state = useExtensionsStore.getState()
  if (state.request !== 0) {
    useExtensionsStore.setState({
      request: 0,
      phase: state.generation === null ? "idle" : "ready",
    })
  }
}

function holdDelta(delta: ContributionDelta): void {
  if (heldDeltas.length < MAX_HELD_DELTAS) heldDeltas.push(delta)
}

/** Read the snapshot again, unless a read is already in flight (its own
 *  catch-up, sent after it answers, covers whatever came before). */
function refetchSnapshot(): void {
  const state = useExtensionsStore.getState()
  if (!state.enabled || state.request !== 0) return
  void state.fetchSnapshot()
}

/** A delta is missing: a snapshot read in flight covers it; a catch-up in
 *  flight may not (it may have been sent before the missing delta), so it
 *  goes once more; a spaced-out read already waiting covers it too;
 *  otherwise read the snapshot. */
function resync(): void {
  const state = useExtensionsStore.getState()
  if (!state.enabled || state.request !== 0 || recoveryTimer !== null) return
  if (catchUpRequest !== 0) {
    catchUpAgain = true
    return
  }
  void state.fetchSnapshot()
}

/** The backend's delta buffer no longer reaches this window's seq (or a
 *  snapshot came back older than what is shown): read the snapshot again,
 *  at once the first time, then spaced out (doubling, up to 30 s) while it
 *  keeps happening, so a backend writing faster than a snapshot round trip
 *  is not asked in a tight loop. A complete delta read ends the streak. */
function recover(): void {
  rolloverStreak += 1
  if (rolloverStreak <= 1) {
    refetchSnapshot()
    return
  }
  if (recoveryTimer !== null) return
  const delay = Math.min(
    RECOVERY_MAX_DELAY_MS,
    RECOVERY_FIRST_DELAY_MS * 2 ** (rolloverStreak - 2)
  )
  recoveryTimer = setTimeout(() => {
    recoveryTimer = null
    refetchSnapshot()
  }, delay)
}

/** The backend says its switch is off. When a settings broadcast was heard
 *  after the read went out (`epoch` is older), the answer may predate the
 *  switch being turned on again: answer `false` and let the caller read
 *  again. Otherwise this window missed the broadcast: hold nothing, void
 *  every read, and turn this window's switch off, which stops the sync; the
 *  backend's next broadcast (or a reconnect's read) turns it on again. */
function turnOffForBackend(epoch: number): boolean {
  if (epoch !== switchEpoch) return false
  resetExtensionsStore()
  primeExtensionsEnabled(false)
  return true
}

/** Put a fold in the state; an `enabled` or `reloaded` delta in it means
 *  contributions the last snapshot does not have (the delta carries none):
 *  ask for them as a changed signal would, so it works even when that
 *  signal was missed, and coalesces with it when not. */
function showFold(generation: string, folded: Folded): void {
  useExtensionsStore.setState({
    seq: folded.seq,
    activations: folded.activations,
    extensions: folded.extensions,
  })
  if (folded.reloadedAt > 0) {
    useExtensionsStore
      .getState()
      .handleChanged({ generation, seq: folded.reloadedAt })
  }
}

function failureText(error: unknown): string {
  return extErrorOf(error)?.message ?? toErrorMessage(error)
}

// ---------------------------------------------------------------------------
// Folding deltas
// ---------------------------------------------------------------------------

interface Folded {
  seq: number
  activations: Map<InstanceId, ActivationId | null>
  extensions: Map<InstanceId, ExtensionContributions>
  /** The seq of the last `enabled`/`reloaded` delta folded in (0: none). */
  reloadedAt: number
}

function replaceBy<T>(
  items: readonly T[],
  matches: (item: T) => boolean,
  next: T
): T[] {
  return items.some(matches)
    ? items.map((item) => (matches(item) ? next : item))
    : [...items, next]
}

/** Apply one delta (the next seq) to `target`. The activation table moves
 *  with activation deltas; any other delta applies only when its activation
 *  is the table's at this point. */
function foldDelta(target: Folded, delta: ContributionDelta): void {
  target.seq = delta.seq
  const { instance, change } = delta
  if (change.kind === "activation") {
    if (change.change === "invalidated") {
      target.activations.delete(instance)
      target.extensions.delete(instance)
      return
    }
    const activation = change.activation ?? null
    if (activation === null) {
      target.activations.delete(instance)
      return
    }
    target.activations.set(instance, activation)
    target.reloadedAt = delta.seq
    // The new activation's contributions come with the snapshot the
    // following `extensions://changed` asks for; until then the old ones
    // stay on screen, under the new activation so its own deltas apply.
    const current = target.extensions.get(instance)
    if (current) {
      target.extensions.set(instance, {
        ...current,
        activation,
        revision: change.revision ?? current.revision,
      })
    }
    return
  }
  if ((target.activations.get(instance) ?? null) !== change.activation) return
  const current = target.extensions.get(instance)
  if (!current) return
  switch (change.kind) {
    case "panelPost": {
      const panels = current.panels.map((view) => {
        if (view.panel.id !== change.panel) return view
        const next: PanelView = { ...view }
        if (change.spec != null) next.spec = change.spec
        if (change.state != null) next.state = change.state
        return next
      })
      target.extensions.set(instance, { ...current, panels })
      return
    }
    case "statusBar": {
      const item = change.item
      target.extensions.set(instance, {
        ...current,
        statusBar: replaceBy(
          current.statusBar,
          (existing) => existing.id === item.id,
          item
        ),
      })
      return
    }
    case "navBadge": {
      const badge = change.badge
      target.extensions.set(instance, {
        ...current,
        navBadges: replaceBy(
          current.navBadges,
          (existing) => existing.panel === badge.panel,
          badge
        ),
      })
      return
    }
    default:
      // A kind this build does not know: numbered, nothing to show.
      return
  }
}

/** `deltas` (consecutive, after `state.seq`) folded into new collections. */
function fold(
  state: Pick<ExtensionsState, "seq" | "activations" | "extensions">,
  deltas: readonly ContributionDelta[]
): Folded {
  const target: Folded = {
    seq: state.seq,
    activations: new Map(state.activations),
    extensions: new Map(state.extensions),
    reloadedAt: 0,
  }
  for (const delta of deltas) foldDelta(target, delta)
  return target
}

/** `snapshot` with the deltas heard during its read that follow it in
 *  order folded on (it may be older than some of them). */
function stage(
  snapshot: ContributionSnapshot,
  held: readonly ContributionDelta[]
): Folded {
  const target: Folded = {
    seq: snapshot.seq,
    activations: new Map<InstanceId, ActivationId | null>(
      snapshot.activations.map(
        (entry) => [entry.instance, entry.activation] as const
      )
    ),
    extensions: new Map<InstanceId, ExtensionContributions>(
      snapshot.extensions.map(
        (extension) => [extension.instance, extension] as const
      )
    ),
    reloadedAt: 0,
  }
  const after = held
    .filter(
      (delta) =>
        delta.generation === snapshot.generation && delta.seq > snapshot.seq
    )
    .sort((a, b) => a.seq - b.seq)
  for (const delta of after) {
    if (delta.seq <= target.seq) continue
    if (delta.seq !== target.seq + 1) break
    foldDelta(target, delta)
  }
  return target
}

export const useExtensionsStore = create<ExtensionsState>()((set, get) => ({
  ...initialState(),

  setEnabled: (enabled) => {
    if (enabled === get().enabled) return
    if (!enabled) {
      resetExtensionsStore()
      return
    }
    set({ enabled: true, phase: "idle" })
  },

  fetchSnapshot: async () => {
    if (!get().enabled) return
    const request = newRequest()
    const epoch = switchEpoch
    // This read covers whatever a spaced-out read or a catch-up still in
    // flight was for: both are void now (a failed read catches up again).
    if (catchUpRequest !== 0) catchUpOwed = true
    cancelRecovery()
    catchUpRequest = 0
    catchUpAgain = false
    heldDeltas = []
    set({ request, phase: "loading" })
    const current = () => get().request === request
    let snapshot: ContributionSnapshot
    try {
      snapshot = await getContributions()
    } catch (error) {
      if (!current()) return
      if (isExtensionsUnsupportedError(error)) {
        // An older backend: nothing to show, nothing to retry.
        set({ request: 0, phase: "unsupported", loadError: null })
        return
      }
      if (isExtensionsDisabledError(error)) {
        if (!turnOffForBackend(epoch)) void get().fetchSnapshot()
        return
      }
      console.error("[Extensions] snapshot read failed:", error)
      set({ request: 0, phase: "error", loadError: failureText(error) })
      // The previous snapshot stays; a catch-up this read (or one it
      // superseded) displaced is still owed.
      if (catchUpOwed) void get().catchUp()
      return
    }
    if (!current()) return
    const staged = stage(snapshot, heldDeltas)
    heldDeltas = []
    const live = get()
    if (live.generation === snapshot.generation && staged.seq < live.seq) {
      // Older than what is shown even with the deltas heard meanwhile (some
      // were missed): showing it would undo them. Keep the state; read
      // again.
      set({ request: 0, phase: "ready" })
      recover()
      return
    }
    shownSnapshot = { generation: snapshot.generation, seq: snapshot.seq }
    set({
      generation: snapshot.generation,
      seq: staged.seq,
      activations: staged.activations,
      extensions: staged.extensions,
      request: 0,
      phase: "ready",
      loadError: null,
    })
    let wanted = pendingChanged
    pendingChanged = null
    if (staged.reloadedAt > snapshot.seq) {
      // An instance replaced after the snapshot: its contributions are not
      // in it, whether or not the changed signal for it was heard.
      const reload: ContributionsChanged = {
        generation: snapshot.generation,
        seq: staged.reloadedAt,
      }
      if (
        wanted === null ||
        wanted.generation !== reload.generation ||
        wanted.seq < reload.seq
      ) {
        wanted = reload
      }
    }
    if (
      wanted &&
      (wanted.generation !== snapshot.generation || wanted.seq > snapshot.seq)
    ) {
      // A change was announced (or an instance replaced) after this
      // snapshot was taken.
      void get().fetchSnapshot()
      return
    }
    await get().catchUp()
  },

  handleChanged: (signal) => {
    const state = get()
    if (!state.enabled) return
    if (
      shownSnapshot &&
      shownSnapshot.generation === signal.generation &&
      signal.seq <= shownSnapshot.seq
    ) {
      return
    }
    if (state.request !== 0) {
      if (
        !pendingChanged ||
        pendingChanged.generation !== signal.generation ||
        pendingChanged.seq < signal.seq
      ) {
        pendingChanged = signal
      }
      return
    }
    void state.fetchSnapshot()
  },

  applyDelta: (delta) => {
    const state = get()
    if (!state.enabled) return
    if (state.request !== 0) holdDelta(delta)
    if (state.generation === null) return
    if (delta.generation !== state.generation) {
      refetchSnapshot()
      return
    }
    if (delta.seq <= state.seq) return
    if (delta.seq !== state.seq + 1) {
      resync()
      return
    }
    showFold(state.generation, fold(state, [delta]))
  },

  applyDeltas: (batch) => {
    const state = get()
    if (!state.enabled) return
    if (state.request !== 0) for (const delta of batch.deltas) holdDelta(delta)
    if (state.generation === null) return
    if (batch.generation !== state.generation) {
      refetchSnapshot()
      return
    }
    if (!batch.complete) {
      recover()
      return
    }
    rolloverStreak = 0
    const fresh = batch.deltas
      .filter(
        (delta) =>
          delta.generation === state.generation && delta.seq > state.seq
      )
      .sort((a, b) => a.seq - b.seq)
    if (fresh.length === 0) return
    for (let index = 0; index < fresh.length; index += 1) {
      if (fresh[index].seq !== state.seq + 1 + index) {
        resync()
        return
      }
    }
    showFold(state.generation, fold(state, fresh))
  },

  catchUp: async () => {
    const { enabled, generation, seq, request } = get()
    if (!enabled || generation === null || request !== 0) return
    const token = newRequest()
    const epoch = switchEpoch
    catchUpRequest = token
    catchUpAgain = false
    catchUpOwed = false
    let batch: ContributionDeltas
    try {
      batch = await getContributionDeltas(generation, seq)
    } catch (error) {
      if (catchUpRequest !== token) return
      catchUpRequest = 0
      catchUpAgain = false
      if (isExtensionsDisabledError(error)) {
        if (!turnOffForBackend(epoch)) await get().catchUp()
        return
      }
      console.error("[Extensions] delta read failed:", error)
      return
    }
    if (catchUpRequest !== token) return
    catchUpRequest = 0
    const again = catchUpAgain
    catchUpAgain = false
    const state = get()
    if (
      !state.enabled ||
      state.request !== 0 ||
      state.generation !== generation
    ) {
      return
    }
    if (!batch.complete && batch.generation === generation && state.seq > seq) {
      // The live stream has moved this window past where this read started,
      // which covers that stretch but says nothing about what came after:
      // ask again from here, once; a rollover again means falling behind,
      // recovered like any other.
      if (rolloverStreak === 0) {
        rolloverStreak = 1
        await get().catchUp()
      } else {
        recover()
      }
      return
    }
    state.applyDeltas(batch)
    if (again) await get().catchUp()
  },

  openPage: (key) => {
    set({ pageTarget: key })
  },

  closePage: () => {
    set({ pageTarget: null })
  },
}))

/** Restore the pristine state (backend switch, tests). Requests in flight
 *  no longer match `request` and are dropped when they answer. */
export function resetExtensionsStore(): void {
  forgetRequests()
  useExtensionsStore.setState(initialState())
}

registerBackendScopedStoreReset(resetExtensionsStore)

/**
 * Keep the store in step with the backend while the switch is on: subscribe
 * to `extensions://changed` and `extensions://delta` first, then read the
 * snapshot; read again on reconnect. Off: nothing at all. Mount once per
 * window, inside the remote-connection gate (the workspace layout, and the
 * settings window if it shows extension data).
 */
export function useExtensionsSync(): void {
  const enabled = useExtensionsEnabled()
  useEffect(() => {
    useExtensionsStore.getState().setEnabled(enabled)
    if (!enabled) return
    let disposed = false
    /** The subscriptions settled: before that the first read is still to
     *  come and covers any signal or reconnect. */
    let subscribed = false
    const unsubscribers: (() => void)[] = []
    const keep = (pending: Promise<() => void>, event: string) =>
      pending.then(
        (unsubscribe) => {
          if (disposed) unsubscribe()
          else unsubscribers.push(unsubscribe)
        },
        (error: unknown) => {
          // Not live, but still worth a read: a reconnect reads again.
          console.error(`[Extensions] subscribe ${event} failed:`, error)
        }
      )
    void (async () => {
      await Promise.all([
        keep(
          onContributionsChanged((signal) => {
            if (subscribed) useExtensionsStore.getState().handleChanged(signal)
          }),
          "extensions://changed"
        ),
        keep(
          onContributionDelta((delta) => {
            useExtensionsStore.getState().applyDelta(delta)
          }),
          "extensions://delta"
        ),
        keep(
          onExperimentalSettingsChanged(() => {
            switchEpoch += 1
          }),
          "experimental-settings://changed"
        ),
      ])
      if (disposed) return
      subscribed = true
      void useExtensionsStore.getState().fetchSnapshot()
    })()
    const offReconnect = onTransportReconnect(() => {
      if (subscribed) void useExtensionsStore.getState().fetchSnapshot()
    })
    return () => {
      disposed = true
      for (const unsubscribe of unsubscribers.splice(0)) unsubscribe()
      offReconnect?.()
      voidReads()
    }
  }, [enabled])
}

/**
 * Tells the backend the language this window shows, whenever it changes and
 * after each reconnect (a restarted server knows none): with the language
 * set to "follow the system" only the interface knows it, and extensions are
 * told it (`initialize.locale`, `locale/changed`). Sent while extensions are
 * off too, so they start in it once turned on.
 */
export function useReportShownLocale(): void {
  const locale = useLocale()
  useEffect(() => {
    const report = () => {
      setExtensionsShownLocale(locale).catch((error: unknown) => {
        console.error(
          "[Extensions] report the interface language failed:",
          error
        )
      })
    }
    report()
    const offReconnect = onTransportReconnect(report)
    return () => offReconnect?.()
  }, [locale])
}

/** The layout bridge for {@link useExtensionsSync} and
 *  {@link useReportShownLocale}. */
export function ExtensionsSync(): null {
  useExtensionsSync()
  useReportShownLocale()
  return null
}

// ---------------------------------------------------------------------------
// Selectors. Pure functions of `extensions` (and the locale-free data in
// it): they return new arrays, so call them in `useMemo` over
// `useExtensionsStore((s) => s.extensions)`, never as a zustand selector.
// Order: by instance id (installed before `dev:` of the same id), then by
// declaration order within an extension.
// ---------------------------------------------------------------------------

/** A panel with the extension it belongs to. */
export interface ExtensionPanelEntry {
  extension: ExtensionContributions
  view: PanelView
}

/** One sidebar navigation row: a panel that declares `nav` (at most one per
 *  extension). */
export interface ExtensionNavEntry {
  extension: ExtensionContributions
  view: PanelView
  /** Its badge's current value, when one is set and the count is above 0. */
  badge: NavBadge | null
}

/** One status bar item with the extension it belongs to (hidden ones are
 *  left out). */
export interface ExtensionStatusBarEntry {
  extension: ExtensionContributions
  item: StatusBarItem
}

/** One command for the palette and the keybinding registry. */
export interface ExtensionCommandEntry {
  extension: ExtensionContributions
  command: CommandContribution
}

/** A declarative contribution with its frontend key `ext:<instance>:<id>`. */
export interface ExtensionContributionEntry<T> {
  /** `formatExtensionKey(instance, contribution.id)`. */
  key: string
  extension: ExtensionContributions
  contribution: T
}

/** The most status bar items one extension shows (plan §8.2). */
const MAX_STATUS_BAR_ITEMS_PER_EXTENSION = 3

/** Selector order: by extension id, the installed copy before its `dev:`
 *  link (the backend's hook chain order). Plain code unit order, as the
 *  backend compares ids. */
function compareInstances(a: InstanceId, b: InstanceId): number {
  const idA = extensionIdOf(a)
  const idB = extensionIdOf(b)
  if (idA !== idB) return idA < idB ? -1 : 1
  const devA = isDevInstance(a)
  const devB = isDevInstance(b)
  if (devA === devB) return 0
  return devA ? 1 : -1
}

function keyedEntries<T extends { id: string }>(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  pick: (extension: ExtensionContributions) => readonly T[]
): ExtensionContributionEntry<T>[] {
  return selectExtensionList(extensions).flatMap((extension) =>
    pick(extension).map((contribution) => ({
      key: formatExtensionKey(extension.instance, contribution.id),
      extension,
      contribution,
    }))
  )
}

/** Every extension, in the selectors' order. */
export function selectExtensionList(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributions[] {
  return [...extensions.values()].sort((a, b) =>
    compareInstances(a.instance, b.instance)
  )
}

/** The panel behind a panel key, or `null` when it is not contributed now. */
export function selectPanel(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  key: PanelKey
): ExtensionPanelEntry | null {
  const parts = parsePanelKey(key)
  if (!parts) return null
  const extension = extensions.get(parts.instance)
  if (!extension) return null
  const view = extension.panels.find((panel) => panel.key === key)
  return view ? { extension, view } : null
}

/** The panels that may show at `placement` (aux tabs: `workspace`). */
export function selectPanelsFor(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  placement: PanelPlacement
): ExtensionPanelEntry[] {
  return selectExtensionList(extensions).flatMap((extension) =>
    extension.panels
      .filter((view) => view.panel.placements.includes(placement))
      .map((view) => ({ extension, view }))
  )
}

/** The sidebar navigation rows. */
export function selectNavEntries(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionNavEntry[] {
  const rows: ExtensionNavEntry[] = []
  for (const extension of selectExtensionList(extensions)) {
    const view = extension.panels.find((panel) => panel.panel.nav != null)
    if (!view) continue
    const badge = view.panel.nav?.badge
      ? (extension.navBadges.find(
          (candidate) =>
            candidate.panel === view.panel.id && candidate.count > 0
        ) ?? null)
      : null
    rows.push({ extension, view, badge })
  }
  return rows
}

/** The visible status bar items (at most 3 per extension). */
export function selectStatusBarItems(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionStatusBarEntry[] {
  return selectExtensionList(extensions).flatMap((extension) =>
    extension.statusBar
      .filter((item) => !item.hidden)
      .slice(0, MAX_STATUS_BAR_ITEMS_PER_EXTENSION)
      .map((item) => ({ extension, item }))
  )
}

/** Every command. */
export function selectCommands(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionCommandEntry[] {
  return selectExtensionList(extensions).flatMap((extension) =>
    extension.commands.map((command) => ({ extension, command }))
  )
}

/** Interface themes (D48). */
export function selectThemes(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<ThemeContribution>[] {
  return keyedEntries(extensions, (extension) => extension.themes)
}

/** Terminal color themes (D48). */
export function selectTerminalThemes(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<TerminalThemeContribution>[] {
  return keyedEntries(extensions, (extension) => extension.terminalThemes)
}

/** Quick messages (D50: string id `ext:<instance>:<id>`). */
export function selectQuickMessages(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<QuickMessageContribution>[] {
  return keyedEntries(extensions, (extension) => extension.quickMessages)
}

/** Automation templates (D50). */
export function selectAutomationTemplates(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<AutomationTemplateContribution>[] {
  return keyedEntries(extensions, (extension) => extension.automationTemplates)
}

/** An image the extension ships (`media` path → data URL), or `null`. */
export function selectMediaUrl(
  extension: ExtensionContributions,
  path: string | null | undefined
): string | null {
  if (!path) return null
  const media = extension.media
  if (!Object.prototype.hasOwnProperty.call(media, path)) return null
  const url: unknown = media[path]
  return typeof url === "string" && url.startsWith("data:") ? url : null
}
