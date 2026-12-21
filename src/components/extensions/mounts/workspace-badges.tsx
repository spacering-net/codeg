"use client"

/**
 * Extension badges at the end of the sidebar's workspace rows (plan §8.5
 * `workspaceBadges`, phase two): the host asks each extension for the
 * visible rows in one debounced batch (`contrib/request` `workspaceBadges`)
 * and shows short text with a tone.
 *
 * Owner after K2: B4. K2 put `<ExtensionWorkspaceBadge folderId>` in
 * `FolderHeader` (`sidebar-conversation-list.tsx`) before the live-activity
 * badge; B4 adds the batching: `<ExtensionWorkspaceBadgesProvider>` at the
 * list's root, one batcher per list.
 *
 * - Visible = mounted: the list is virtual, so a row scrolled out of view is
 *   not in the DOM and its badge component is gone. Each badge registers its
 *   folder while mounted (counted: the sticky header and the drag surface
 *   mount a second copy of a row).
 * - When the visible set or an extension's activation changes, the batcher
 *   waits {@link BADGE_DEBOUNCE_MS}, then asks every extension that declares
 *   a badge for all visible rows, at most {@link MAX_BADGE_BATCH} ids per
 *   request (more go in further requests of the same round, one after the
 *   other). An extension with a round in flight is not asked again until it
 *   ends; then the batcher asks again if the set has changed meanwhile.
 * - An answer is used only when the activation it was asked of is still the
 *   extension's current one, and only for the rows still visible; the rest
 *   is dropped. A failed request (an extension error, or the command
 *   refused) shows nothing and keeps what was shown.
 * - There is no push channel for badges: they refresh when the rows change
 *   or the extension is reloaded.
 * - Extensions off: no badge renders, the batcher is not attached to the
 *   store and sends nothing.
 */

import {
  createContext,
  useContext,
  useEffect,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"

import {
  useExtensionName,
  useExtensionUiEnabled,
  type ExtensionNameSource,
} from "@/components/extensions/use-extension-ui"
import { contribRequest } from "@/lib/extensions/api"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ActivationId,
  CallOutcome,
  ExtensionContributions,
  InstanceId,
  LocalizedText,
  MountDeclarations,
  StatusBarTone,
  WorkspaceBadgesInput,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import {
  selectExtensionList,
  useExtensionsStore,
  type ExtensionsState,
} from "@/stores/extensions-store"

/** Quiet time after the visible rows change before the batch goes out. */
export const BADGE_DEBOUNCE_MS = 300
/** `codeg_extension::mounts::MAX_BADGE_BATCH`: folder ids per request. */
export const MAX_BADGE_BATCH = 200
/** `codeg_extension::mounts::MAX_BADGE_TEXT_CHARS`: the backend checks it;
 *  the host checks it again and drops a longer badge. */
export const MAX_BADGE_TEXT_CHARS = 12

const TONES: readonly StatusBarTone[] = [
  "neutral",
  "attention",
  "success",
  "warning",
  "error",
]

/** One badge as shown on a row. */
export interface ShownWorkspaceBadge {
  instance: InstanceId
  /** The extension, for its name when the declaration has no title. */
  extension: ExtensionNameSource
  /** The declaration's title (screen readers). */
  title: LocalizedText
  text: string
  tone: StatusBarTone
  tooltip: string | null
}

/** One extension that declares a row badge, at its current activation. */
interface DeclaredBadge {
  instance: InstanceId
  activation: ActivationId
  /** The declaration id (`contrib/request`'s `id`). */
  id: string
  title: LocalizedText
  extension: ExtensionNameSource
}

/** What an extension answered for the rows, under one activation. */
interface AnsweredBadges {
  activation: ActivationId
  id: string
  badges: Map<number, ShownWorkspaceBadge>
}

/** The last round sent to an extension: its activation, declaration and
 *  the rows (each with the mount it was asked for). */
interface SentRound {
  activation: ActivationId
  id: string
  rows: string
}

/** A visible row and its mount: a row that scrolled away and back is a new
 *  mount, so an answer asked for the old one does not apply to it. */
interface VisibleRow {
  folderId: number
  mount: number
}

/**
 * The request out to each extension, across batchers: closing the sidebar
 * unmounts the list (and its batcher) while a request may still be out; the
 * batcher of the reopened list waits for it instead of sending a second.
 */
const outstanding = new Map<InstanceId, Promise<unknown>>()

const NO_BADGES: readonly ShownWorkspaceBadge[] = []

/** The phase-two mount declarations of one extension (see
 *  `sidebar-views.tsx`: the widening keeps this compiling before and after
 *  `types.gen.ts` carries `mounts`). */
function mountsOf(extension: ExtensionContributions): MountDeclarations | null {
  return (
    (
      extension as ExtensionContributions & {
        mounts?: MountDeclarations | null
      }
    ).mounts ?? null
  )
}

/** The extensions that declare a row badge and are live (their activation
 *  is the table's), in the selectors' order. */
function declaredBadges(
  state: Pick<ExtensionsState, "enabled" | "extensions" | "activations">
): DeclaredBadge[] {
  if (!state.enabled) return []
  return selectExtensionList(state.extensions).flatMap((extension) => {
    if (
      (state.activations.get(extension.instance) ?? null) !==
      extension.activation
    ) {
      return []
    }
    // At most one per extension (the manifest check holds it to that).
    const declaration = mountsOf(extension)?.workspaceBadges?.[0]
    if (!declaration) return []
    return [
      {
        instance: extension.instance,
        activation: extension.activation,
        id: declaration.id,
        title: declaration.title,
        extension: { instance: extension.instance, title: extension.title },
      },
    ]
  })
}

/** The extension's current activation, or `null` (away, or extensions off). */
function currentActivation(instance: InstanceId): ActivationId | null {
  const state = useExtensionsStore.getState()
  if (!state.enabled) return null
  return state.activations.get(instance) ?? null
}

/** One row's badge from an answer, or `null` when there is none or it does
 *  not hold (the backend validated it; text is checked again). */
function badgeFrom(
  declared: DeclaredBadge,
  raw: unknown
): ShownWorkspaceBadge | null {
  if (!raw || typeof raw !== "object") return null
  const entry = raw as Record<string, unknown>
  const text = entry.text
  if (typeof text !== "string" || text.trim().length === 0) return null
  if (Array.from(text).length > MAX_BADGE_TEXT_CHARS) return null
  const tone = TONES.find((candidate) => candidate === entry.tone) ?? "neutral"
  const tooltip =
    typeof entry.tooltip === "string" && entry.tooltip.trim().length > 0
      ? entry.tooltip
      : null
  return {
    instance: declared.instance,
    extension: declared.extension,
    title: declared.title,
    text,
    tone,
    tooltip,
  }
}

function sameBadge(
  a: ShownWorkspaceBadge | undefined,
  b: ShownWorkspaceBadge
): boolean {
  return (
    a !== undefined &&
    a.text === b.text &&
    a.tone === b.tone &&
    a.tooltip === b.tooltip &&
    a.title === b.title
  )
}

/** The `badges` map of an ok answer, or `null` when it is not one. */
function badgesOfAnswer(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== "object") return null
  const badges = (value as Record<string, unknown>).badges
  if (!badges || typeof badges !== "object" || Array.isArray(badges)) {
    return null
  }
  return badges as Record<string, unknown>
}

/**
 * The batcher of one list. Not React state: the badge components subscribe
 * to their own row's entry, so an answer re-renders only the rows whose
 * badges changed (and never `FolderHeader` itself).
 */
export class WorkspaceBadgeBatcher {
  /** Folder id → how many mounted badge components show it. */
  private readonly mounted = new Map<number, number>()
  /** Folder id → its current mount (new each time it goes from 0 to 1). */
  private readonly mounts = new Map<number, number>()
  private mountCounter = 0
  private readonly answered = new Map<InstanceId, AnsweredBadges>()
  private readonly sent = new Map<InstanceId, SentRound>()
  private readonly inFlight = new Set<InstanceId>()
  private readonly listeners = new Set<() => void>()
  /** Folder id → its badges, one array per change (snapshot identity). */
  private readonly shown = new Map<number, readonly ShownWorkspaceBadge[]>()
  private declared: DeclaredBadge[] = []
  private timer: ReturnType<typeof setTimeout> | null = null
  private attached = false
  /** Bumped on detach: a round from before it is dropped. */
  private generation = 0

  /** Follow the extensions store; returns the detach. */
  attach(): () => void {
    this.attached = true
    const unsubscribe = useExtensionsStore.subscribe((state, previous) => {
      if (
        state.enabled !== previous.enabled ||
        state.extensions !== previous.extensions ||
        state.activations !== previous.activations
      ) {
        this.sync()
      }
    })
    this.sync()
    return () => {
      unsubscribe()
      this.detach()
    }
  }

  private detach(): void {
    this.attached = false
    this.generation += 1
    if (this.timer !== null) clearTimeout(this.timer)
    this.timer = null
    this.declared = []
    this.sent.clear()
    this.inFlight.clear()
    const rows = new Set<number>()
    for (const answer of this.answered.values()) {
      for (const row of answer.badges.keys()) rows.add(row)
    }
    this.answered.clear()
    this.refresh(rows)
  }

  /** A badge component shows `folderId` while mounted; returns the
   *  unregister. */
  register(folderId: number): () => void {
    const count = this.mounted.get(folderId) ?? 0
    this.mounted.set(folderId, count + 1)
    if (count === 0) {
      this.mountCounter += 1
      this.mounts.set(folderId, this.mountCounter)
      this.schedule()
    }
    let registered = true
    return () => {
      if (!registered) return
      registered = false
      const left = (this.mounted.get(folderId) ?? 1) - 1
      if (left > 0) {
        this.mounted.set(folderId, left)
        return
      }
      this.mounted.delete(folderId)
      this.mounts.delete(folderId)
      this.schedule()
    }
  }

  /** For `useSyncExternalStore`. */
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /** The badges shown on a row (the same array until they change). */
  badgesOf(folderId: number): readonly ShownWorkspaceBadge[] {
    return this.shown.get(folderId) ?? NO_BADGES
  }

  /** The store moved: drop the answers of activations that are gone, and
   *  ask again where an extension was (re)activated. */
  private sync(): void {
    if (!this.attached) return
    const next = declaredBadges(useExtensionsStore.getState())
    const rows = new Set<number>()
    for (const [instance, answer] of this.answered) {
      const declared = next.find((entry) => entry.instance === instance)
      if (
        !declared ||
        declared.activation !== answer.activation ||
        declared.id !== answer.id
      ) {
        this.answered.delete(instance)
        for (const row of answer.badges.keys()) rows.add(row)
      }
    }
    for (const [instance, last] of [...this.sent]) {
      const declared = next.find((entry) => entry.instance === instance)
      if (
        !declared ||
        declared.activation !== last.activation ||
        declared.id !== last.id
      ) {
        this.sent.delete(instance)
      }
    }
    this.declared = next
    this.refresh(rows)
    // Most store changes are other contributions' deltas: a debounce
    // already pending is left to run rather than pushed back, so a busy
    // panel cannot starve the badges.
    if (this.timer === null && this.needsRound()) this.schedule()
  }

  /** The visible rows, as the request sends them (ascending). */
  private visibleRows(): VisibleRow[] {
    return [...this.mounted.keys()]
      .sort((a, b) => a - b)
      .map((folderId) => ({
        folderId,
        mount: this.mounts.get(folderId) ?? 0,
      }))
  }

  /** The rows and their mounts, as one string. */
  private static signature(rows: readonly VisibleRow[]): string {
    return rows.map((row) => `${row.folderId}@${row.mount}`).join(",")
  }

  /** Whether the row is still mounted as it was when it was asked for. */
  private stillMounted(row: VisibleRow): boolean {
    return this.mounts.get(row.folderId) === row.mount
  }

  /** Whether the round sent last to `declared` covers `rows`. */
  private covered(declared: DeclaredBadge, rows: string): boolean {
    const last = this.sent.get(declared.instance)
    return (
      last !== undefined &&
      last.activation === declared.activation &&
      last.id === declared.id &&
      last.rows === rows
    )
  }

  /** Whether some idle extension has not been asked for these rows under
   *  its current activation. */
  private needsRound(): boolean {
    if (this.mounted.size === 0) return false
    const rows = WorkspaceBadgeBatcher.signature(this.visibleRows())
    return this.declared.some(
      (declared) =>
        !this.inFlight.has(declared.instance) && !this.covered(declared, rows)
    )
  }

  private schedule(): void {
    if (!this.attached) return
    if (this.timer !== null) clearTimeout(this.timer)
    this.timer = setTimeout(() => {
      this.timer = null
      this.flush()
    }, BADGE_DEBOUNCE_MS)
  }

  private flush(): void {
    if (!this.attached) return
    const rows = this.visibleRows()
    if (rows.length === 0) return
    const signature = WorkspaceBadgeBatcher.signature(rows)
    for (const declared of this.declared) {
      if (this.inFlight.has(declared.instance)) continue
      if (this.covered(declared, signature)) continue
      const busy = outstanding.get(declared.instance)
      if (busy) {
        // Another list's request (this sidebar before it was closed) is
        // still out: ask once it has settled.
        const generation = this.generation
        void busy.then(
          () => this.retryAfter(generation),
          () => this.retryAfter(generation)
        )
        continue
      }
      this.sent.set(declared.instance, {
        activation: declared.activation,
        id: declared.id,
        rows: signature,
      })
      void this.round(declared, rows)
    }
  }

  private retryAfter(generation: number): void {
    if (generation !== this.generation || this.timer !== null) return
    if (this.needsRound()) this.schedule()
  }

  /** Whether an answer to a request made for `declared` still applies. */
  private stillCurrent(declared: DeclaredBadge, generation: number): boolean {
    return (
      this.attached &&
      generation === this.generation &&
      currentActivation(declared.instance) === declared.activation &&
      this.declared.some(
        (entry) =>
          entry.instance === declared.instance &&
          entry.activation === declared.activation &&
          entry.id === declared.id
      )
    )
  }

  /** Ask one extension for `rows`, a batch at a time. */
  private async round(
    declared: DeclaredBadge,
    rows: readonly VisibleRow[]
  ): Promise<void> {
    const generation = this.generation
    this.inFlight.add(declared.instance)
    try {
      for (let start = 0; start < rows.length; start += MAX_BADGE_BATCH) {
        // Rows that scrolled away during the earlier batches are not asked.
        const batch = rows
          .slice(start, start + MAX_BADGE_BATCH)
          .filter((row) => this.stillMounted(row))
        if (batch.length === 0) continue
        const input: WorkspaceBadgesInput = {
          folderIds: batch.map((row) => String(row.folderId)),
        }
        let outcome: CallOutcome | null = null
        const request = contribRequest({
          instance: declared.instance,
          kind: "workspaceBadges",
          id: declared.id,
          input,
        })
        outstanding.set(declared.instance, request)
        try {
          outcome = await request
        } catch (error) {
          // The command was refused (extensions just switched off, a
          // backend switch, an older server): badges stay as they are.
          console.debug("[Extensions] workspace badges refused:", error)
        } finally {
          if (outstanding.get(declared.instance) === request) {
            outstanding.delete(declared.instance)
          }
        }
        if (!this.stillCurrent(declared, generation)) return
        if (outcome?.kind === "ok") {
          this.apply(declared, batch, outcome.value)
        } else if (outcome?.kind === "error") {
          console.debug(
            "[Extensions] workspace badges failed:",
            declared.instance,
            outcome.error
          )
        }
      }
    } finally {
      if (generation === this.generation) {
        this.inFlight.delete(declared.instance)
        if (this.needsRound()) this.schedule()
      }
    }
  }

  /** Take one answer for `batch`: only the rows still mounted as they were
   *  when asked for. */
  private apply(
    declared: DeclaredBadge,
    batch: readonly VisibleRow[],
    value: unknown
  ): void {
    const badges = badgesOfAnswer(value)
    if (!badges) return
    let answer = this.answered.get(declared.instance)
    if (
      !answer ||
      answer.activation !== declared.activation ||
      answer.id !== declared.id
    ) {
      answer = {
        activation: declared.activation,
        id: declared.id,
        badges: new Map(),
      }
      this.answered.set(declared.instance, answer)
    }
    const rows = new Set<number>()
    for (const asked of batch) {
      // Scrolled away since the request (even if back by now): its part of
      // the answer is dropped.
      if (!this.stillMounted(asked)) continue
      const row = asked.folderId
      const key = String(row)
      const badge = Object.prototype.hasOwnProperty.call(badges, key)
        ? badgeFrom(declared, badges[key])
        : null
      const before = answer.badges.get(row)
      if (badge) {
        if (sameBadge(before, badge)) continue
        answer.badges.set(row, badge)
        rows.add(row)
      } else if (before) {
        answer.badges.delete(row)
        rows.add(row)
      }
    }
    this.refresh(rows)
  }

  /** Rebuild the shown badges of `rows` and tell the subscribers. */
  private refresh(rows: ReadonlySet<number>): void {
    if (rows.size === 0) return
    for (const row of rows) {
      const list: ShownWorkspaceBadge[] = []
      for (const declared of this.declared) {
        const badge = this.answered.get(declared.instance)?.badges.get(row)
        if (badge) list.push(badge)
      }
      if (list.length === 0) this.shown.delete(row)
      else this.shown.set(row, list)
    }
    for (const listener of [...this.listeners]) listener()
  }
}

const BadgesContext = createContext<WorkspaceBadgeBatcher | null>(null)

/**
 * The badge batcher of one sidebar list: wrap the list's root (every
 * `FolderHeader` copy, the sticky one and the drag surface's included). It
 * adds no element. Extensions off: no batcher (badges render nothing).
 */
export function ExtensionWorkspaceBadgesProvider({
  children,
}: {
  children: ReactNode
}) {
  const enabled = useExtensionUiEnabled()
  const [batcher] = useState(() => new WorkspaceBadgeBatcher())
  useEffect(() => {
    if (!enabled) return
    return batcher.attach()
  }, [batcher, enabled])
  return (
    <BadgesContext.Provider value={enabled ? batcher : null}>
      {children}
    </BadgesContext.Provider>
  )
}

export interface ExtensionWorkspaceBadgeProps {
  /** The row's folder. */
  folderId: number
}

/** The extensions' badges of one workspace row. */
export function ExtensionWorkspaceBadge({
  folderId,
}: ExtensionWorkspaceBadgeProps) {
  const enabled = useExtensionUiEnabled()
  const batcher = useContext(BadgesContext)
  if (!enabled || !batcher) return null
  return <RowBadges batcher={batcher} folderId={folderId} />
}

function RowBadges({
  batcher,
  folderId,
}: {
  batcher: WorkspaceBadgeBatcher
  folderId: number
}) {
  useEffect(() => batcher.register(folderId), [batcher, folderId])
  const badges = useSyncExternalStore(
    batcher.subscribe,
    () => batcher.badgesOf(folderId),
    () => NO_BADGES
  )
  if (badges.length === 0) return null
  return (
    <>
      {badges.map((badge) => (
        <BadgeChip key={badge.instance} badge={badge} />
      ))}
    </>
  )
}

/** The row's live-activity chip geometry (`FolderHeader`), hidden while the
 *  list is narrower than 12rem (the list root is `@container/workspace-list`). */
const BADGE_CLASS =
  "hidden h-[0.9375rem] min-w-[1rem] shrink-0 items-center justify-center whitespace-nowrap rounded-[calc(var(--radius)*0.5)] px-[0.25rem] text-[0.625rem] font-semibold leading-none @[12rem]/workspace-list:inline-flex"

/** Light-tint tones: the sidebar count chips' primary and red, the semantic
 *  `tone-*` colors, muted grey. */
const BADGE_TONE_CLASS: Record<StatusBarTone, string> = {
  neutral: "bg-muted text-muted-foreground",
  attention: "bg-primary/10 text-primary",
  success: "bg-tone-success/10 text-tone-success",
  warning: "bg-tone-warning/10 text-tone-warning",
  error: "bg-destructive/15 text-destructive",
}

function BadgeChip({ badge }: { badge: ShownWorkspaceBadge }) {
  const t = useTranslations("extensions.B4")
  const text = useExtensionText()
  const nameOf = useExtensionName()
  // Extension text, shown as text only.
  const title = text(badge.title).trim() || nameOf(badge.extension)
  const label = t("badge.label", { title, text: badge.text })
  return (
    <span
      title={badge.tooltip ?? label}
      data-extension-badge={badge.instance}
      data-tone={badge.tone}
      className={cn(BADGE_CLASS, BADGE_TONE_CLASS[badge.tone])}
    >
      <span aria-hidden="true">{badge.text}</span>
      <span className="sr-only">{label}</span>
    </span>
  )
}
