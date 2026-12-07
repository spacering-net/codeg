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

import { useEffect } from "react"
import { create } from "zustand"

import { useExtensionsEnabled } from "@/lib/extensions/experimental"
import { notImplemented } from "@/lib/extensions/not-implemented"
import type {
  ActivationId,
  AutomationTemplateContribution,
  CommandContribution,
  ContributionDelta,
  ContributionDeltas,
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

export const useExtensionsStore = create<ExtensionsState>()(() => ({
  ...initialState(),

  setEnabled: () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  fetchSnapshot: async () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  handleChanged: () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  applyDelta: () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  applyDeltas: () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  catchUp: async () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  openPage: () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
  closePage: () => {
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  },
}))

/** Restore the pristine state (backend switch, tests). Requests in flight
 *  no longer match `request` and are dropped when they answer. */
export function resetExtensionsStore(): void {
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
    if (!enabled) return
    // NOT_IMPLEMENTED(U2)
    throw notImplemented("U2")
  }, [enabled])
}

/** The layout bridge for {@link useExtensionsSync}. */
export function ExtensionsSync(): null {
  useExtensionsSync()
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

/** Every extension, in the selectors' order. */
export function selectExtensionList(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributions[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** The panel behind a panel key, or `null` when it is not contributed now. */
export function selectPanel(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  key: PanelKey
): ExtensionPanelEntry | null {
  void extensions
  void key
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** The panels that may show at `placement` (aux tabs: `workspace`). */
export function selectPanelsFor(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  placement: PanelPlacement
): ExtensionPanelEntry[] {
  void extensions
  void placement
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** The sidebar navigation rows. */
export function selectNavEntries(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionNavEntry[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** The visible status bar items (at most 3 per extension). */
export function selectStatusBarItems(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionStatusBarEntry[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** Every command. */
export function selectCommands(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionCommandEntry[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** Interface themes (D48). */
export function selectThemes(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<ThemeContribution>[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** Terminal color themes (D48). */
export function selectTerminalThemes(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<TerminalThemeContribution>[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** Quick messages (D50: string id `ext:<instance>:<id>`). */
export function selectQuickMessages(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<QuickMessageContribution>[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** Automation templates (D50). */
export function selectAutomationTemplates(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): ExtensionContributionEntry<AutomationTemplateContribution>[] {
  void extensions
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}

/** An image the extension ships (`media` path → data URL), or `null`. */
export function selectMediaUrl(
  extension: ExtensionContributions,
  path: string | null | undefined
): string | null {
  void extension
  void path
  // NOT_IMPLEMENTED(U2)
  throw notImplemented("U2")
}
