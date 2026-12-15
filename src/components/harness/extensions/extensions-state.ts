/**
 * Harness › Extensions: the state that outlives the page (slots), the reads
 * that fill it, and the dialogs the section opens.
 *
 * Same rules as `mcp-install-state.ts`:
 * - every read takes a request number from one module-level counter and
 *   drops its answer (success or failure) when the slot holds another one by
 *   then; the counter never goes back, so an answer from before a reset can
 *   never match;
 * - after a write the list is read again rather than patched with the
 *   write's answer;
 * - nothing secret goes into a slot (the npm token stays in its input).
 *
 * Only reached while "Experimental: Extensions" is on: the section, the
 * discovery page's source switch and the tab count check the switch before
 * they call anything here.
 */

import { toErrorMessage } from "@/lib/app-error"
import {
  checkExtensionUpdates,
  getExtension,
  getExtensionIndexEntries,
  getExtensionSources,
  listExtensions,
  refreshExtensionIndexes,
  previewInstall,
  previewUpdate,
} from "@/lib/extensions/api"
import {
  extErrorOf,
  isExtensionsDisabledError,
  isExtensionsUnsupportedError,
} from "@/lib/extensions/errors"
import type {
  ExtensionDetail,
  ExtensionId,
  ExtensionListItem,
  ExtensionSourcesView,
  ExtensionUpdateStatus,
  IndexListing,
  IndexStatus,
  InstallPreviewResponse,
  InstanceId,
  SourceSpec,
} from "@/lib/extensions/types.gen"
import { defineHarnessSlot, type HarnessSlotStore } from "@/lib/harness-slots"
import { useExtensionsStore } from "@/stores/extensions-store"
import type { DiscoverSource } from "./discover-source-switch"

// ---------------------------------------------------------------------------
// Failures
// ---------------------------------------------------------------------------

/** A failed extension command, as the section shows it. Plain data, so it
 *  can sit in a slot. */
export interface ExtFailure {
  /** `disabled`: the switch is off on the backend; `unsupported`: an older
   *  backend without extension commands. */
  kind: "disabled" | "unsupported" | "failed"
  message: string
}

/**
 * What to say about a failed extension command: the extension error's own
 * message when the rejection carries one (the backend's wording, e.g. why a
 * source cannot be installed while `CODEG_HARNESS=off`), else the
 * transport's.
 */
export function extMessageOf(error: unknown): string {
  const ext = extErrorOf(error)
  const message = ext?.message.trim()
  if (message) return message
  return toErrorMessage(error)
}

export function extFailureOf(error: unknown): ExtFailure {
  const message = extMessageOf(error)
  if (isExtensionsDisabledError(error)) return { kind: "disabled", message }
  if (isExtensionsUnsupportedError(error)) {
    return { kind: "unsupported", message }
  }
  return { kind: "failed", message }
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

/** One read's state; the last value stays while the next one is read and
 *  when it fails, so the list never flashes empty. */
export interface Loaded<T> {
  phase: "idle" | "loading" | "ready" | "error"
  value: T | null
  failure: ExtFailure | null
  request: number
}

function idleLoaded<T>(): Loaded<T> {
  return { phase: "idle", value: null, failure: null, request: 0 }
}

// One counter for every read here, outside the slots (see the file comment).
let lastRequest = 0
const newRequest = () => ++lastRequest

/** The switch as this window's `ExtensionsSync` mirrors it. Reads check it
 *  when they start, so an action that settles after the switch went off
 *  does not set off another request. */
function extensionsOn(): boolean {
  return useExtensionsStore.getState().enabled
}

/** Installed extensions and development links (`extensions_list`). */
export const EXTENSIONS_LIST = defineHarnessSlot<Loaded<ExtensionListItem[]>>(
  "extensions",
  () => idleLoaded<ExtensionListItem[]>()
)

/** The row whose detail is open. */
export const EXTENSIONS_SELECTED = defineHarnessSlot<InstanceId | null>(
  "extensions",
  () => null
)

/** The detail's tabs. */
export type ExtensionDetailTab = "about" | "settings" | "grants" | "logs"

/** The tab the open detail shows, kept for that extension: another
 *  extension's detail opens on its own first tab. */
export const EXTENSION_DETAIL_TAB = defineHarnessSlot<{
  instance: InstanceId
  tab: ExtensionDetailTab
} | null>("extensions", () => null)

/** Show `tab` of `instance`'s detail. */
export function showExtensionTab(
  slots: HarnessSlotStore,
  instance: InstanceId,
  tab: ExtensionDetailTab
): void {
  slots.set(EXTENSION_DETAIL_TAB, { instance, tab })
}

/** The section's search box. */
export const EXTENSIONS_QUERY = defineHarnessSlot<string>(
  "extensions",
  () => ""
)

/** The open detail (`extensions_get`). */
export interface ExtensionDetailState extends Loaded<ExtensionDetail> {
  instance: InstanceId | null
}

export const EXTENSION_DETAIL = defineHarnessSlot<ExtensionDetailState>(
  "extensions",
  () => ({ instance: null, ...idleLoaded<ExtensionDetail>() })
)

/** "Check now" on a detail, by extension id. */
export interface UpdateCheckState {
  phase: "checking" | "done" | "error"
  status: ExtensionUpdateStatus | null
  /** Why the check failed. */
  message: string | null
  request: number
}

export const EXTENSION_UPDATE_CHECKS = defineHarnessSlot<
  Readonly<Record<string, UpdateCheckState>>
>("extensions", () => ({}))

/** The "extension sources" settings (`extensions_sources_get`). */
export const EXTENSION_SOURCES = defineHarnessSlot<
  Loaded<ExtensionSourcesView>
>("extensions", () => idleLoaded<ExtensionSourcesView>())

/** Which source the discovery page lists: the official catalog or an
 *  added index. */
export const DISCOVER_EXTENSION_SOURCE = defineHarnessSlot<DiscoverSource>(
  "discover",
  () => "official"
)

/** The entries of the index the discovery page lists. */
export interface IndexEntriesState extends Loaded<IndexListing> {
  url: string | null
}

export const DISCOVER_INDEX_ENTRIES = defineHarnessSlot<IndexEntriesState>(
  "discover",
  () => ({ url: null, ...idleLoaded<IndexListing>() })
)

/** The search box while an index is listed: kept apart from the catalog's,
 *  so what is typed to search a private index never goes to the official
 *  catalog. */
export const DISCOVER_INDEX_QUERY = defineHarnessSlot<string>(
  "discover",
  () => ""
)

/** Read the extensions list again. */
export async function reloadExtensions(
  slots: HarnessSlotStore
): Promise<ExtensionListItem[] | null> {
  if (!extensionsOn()) return null
  const request = newRequest()
  slots.set(
    EXTENSIONS_LIST,
    (prev): Loaded<ExtensionListItem[]> => ({
      ...prev,
      phase: "loading",
      request,
    })
  )
  const current = () => slots.get(EXTENSIONS_LIST).request === request
  try {
    const value = await listExtensions()
    // What this read found, even when a newer read is the one shown.
    if (!current()) return value
    slots.set(
      EXTENSIONS_LIST,
      (prev): Loaded<ExtensionListItem[]> => ({
        ...prev,
        phase: "ready",
        value,
        failure: null,
      })
    )
    return value
  } catch (error) {
    if (current()) {
      slots.set(
        EXTENSIONS_LIST,
        (prev): Loaded<ExtensionListItem[]> => ({
          ...prev,
          phase: "error",
          failure: extFailureOf(error),
        })
      )
    }
    return null
  }
}

/** Read one extension's detail. Switching to another instance drops what
 *  the previous one showed. */
export async function reloadExtensionDetail(
  slots: HarnessSlotStore,
  instance: InstanceId
): Promise<void> {
  if (!extensionsOn()) return
  const request = newRequest()
  slots.set(
    EXTENSION_DETAIL,
    (prev): ExtensionDetailState =>
      prev.instance === instance
        ? { ...prev, phase: "loading", request }
        : {
            instance,
            phase: "loading",
            value: null,
            failure: null,
            request,
          }
  )
  const current = () => {
    const state = slots.get(EXTENSION_DETAIL)
    return state.request === request && state.instance === instance
  }
  try {
    const value = await getExtension(instance)
    if (!current()) return
    slots.set(
      EXTENSION_DETAIL,
      (prev): ExtensionDetailState => ({
        ...prev,
        phase: "ready",
        value,
        failure: null,
      })
    )
  } catch (error) {
    if (!current()) return
    slots.set(
      EXTENSION_DETAIL,
      (prev): ExtensionDetailState => ({
        ...prev,
        phase: "error",
        failure: extFailureOf(error),
      })
    )
  }
}

/** The list, and the open detail with it: after every action and on
 *  `extensions://installs-changed` (for `instance`, or for all when absent).
 *  The detail is read once the list is, and not when the new list no longer
 *  has it (it was just uninstalled: reading it would only fail). */
export function reloadExtensionsView(
  slots: HarnessSlotStore,
  instance?: InstanceId | null
): void {
  const open = slots.get(EXTENSIONS_SELECTED)
  const listed = reloadExtensions(slots)
  if (open === null || (instance != null && instance !== open)) return
  void listed.then((list) => {
    if (slots.get(EXTENSIONS_SELECTED) !== open) return
    if (list !== null && !list.some((entry) => entry.instance === open)) {
      return
    }
    void reloadExtensionDetail(slots, open)
  })
}

/** How long an `extensions://installs-changed` waits for the rest of its
 *  burst (an extension restarting after crashes sends one each time). */
export const INSTALLS_CHANGED_COALESCE_MS = 250

/** What {@link coalesceInstallsChanged} hands back. */
export interface InstallsChangedCoalescer {
  /** One event, for `instance` (`null`: for all). */
  cue: (instance: InstanceId | null) => void
  /** Drop the reload still to come (unmounting). */
  cancel: () => void
}

/**
 * One reload per burst of `extensions://installs-changed`: the first event
 * schedules `reload` {@link INSTALLS_CHANGED_COALESCE_MS} later (the events
 * meanwhile join it), for the instance every event of the burst named, or
 * `null` (all) when they named several or none.
 */
export function coalesceInstallsChanged(
  reload: (instance: InstanceId | null) => void
): InstallsChangedCoalescer {
  let timer: ReturnType<typeof setTimeout> | null = null
  /** `undefined`: no event yet in this burst. */
  let target: InstanceId | null | undefined
  return {
    cue: (instance) => {
      target = target === undefined || target === instance ? instance : null
      if (timer !== null) return
      timer = setTimeout(() => {
        timer = null
        const named = target ?? null
        target = undefined
        reload(named)
      }, INSTALLS_CHANGED_COALESCE_MS)
    },
    cancel: () => {
      if (timer !== null) clearTimeout(timer)
      timer = null
      target = undefined
    },
  }
}

/** Read the extension sources again. */
export async function reloadExtensionSources(
  slots: HarnessSlotStore
): Promise<void> {
  if (!extensionsOn()) return
  const request = newRequest()
  slots.set(
    EXTENSION_SOURCES,
    (prev): Loaded<ExtensionSourcesView> => ({
      ...prev,
      phase: "loading",
      request,
    })
  )
  const current = () => slots.get(EXTENSION_SOURCES).request === request
  try {
    const value = await getExtensionSources()
    if (!current()) return
    slots.set(
      EXTENSION_SOURCES,
      (prev): Loaded<ExtensionSourcesView> => ({
        ...prev,
        phase: "ready",
        value,
        failure: null,
      })
    )
  } catch (error) {
    if (!current()) return
    slots.set(
      EXTENSION_SOURCES,
      (prev): Loaded<ExtensionSourcesView> => ({
        ...prev,
        phase: "error",
        failure: extFailureOf(error),
      })
    )
  }
}

/** `name` unless it is missing or blank. */
function named(name: string | null | undefined): string | null {
  return name?.trim() ? name : null
}

/** What an index is called: the name the user gave it, else its own, else
 *  a short form of its address ({@link shortIndexUrl}). */
export function indexDisplayName(status: IndexStatus): string {
  return (
    named(status.subscription.name) ??
    named(status.indexName) ??
    shortIndexUrl(status.subscription.url)
  )
}

/** What a listing is called: its name, else a short form of its address. */
export function indexListingName(listing: IndexListing): string {
  return named(listing.name) ?? shortIndexUrl(listing.url)
}

/** An index address as the interface shows it: scheme, host, port and
 *  path, never its user, password, query or fragment (any may carry a
 *  credential), like the backend's `shown_url`. */
export function shownIndexUrl(url: string): string {
  try {
    const parsed = new URL(url)
    return `${parsed.protocol}//${parsed.host}${parsed.pathname}`
  } catch {
    return url.replace(/[?#].*$/, "").replace(/^([^/]*\/\/)[^/]*@/, "$1")
  }
}

/** An index with no name, named by its address: host (and port), then at
 *  most the first two folders of the path, without the file name and
 *  without GitLab's `/-/…` (`gitlab.acme.dev/codeg/index-repo` for
 *  `https://gitlab.acme.dev/codeg/index-repo/-/raw/main/index.json`).
 *  Never its user, password, query or fragment. */
export function shortIndexUrl(url: string): string {
  let parsed: URL
  try {
    parsed = new URL(url)
  } catch {
    return shownIndexUrl(url)
  }
  const folders: string[] = []
  for (const segment of parsed.pathname.split("/")) {
    if (!segment) continue
    if (segment === "-") break
    folders.push(segment)
  }
  if (folders.length > 0 && folders[folders.length - 1].includes(".")) {
    folders.pop()
  }
  return [parsed.host, ...folders.slice(0, 2)].join("/")
}

/** An index's entries were read, which fetches the index on the backend
 *  when nothing was kept: the sources read before that name it as the
 *  listing does (the source switch would show its address otherwise). */
function noteIndexName(slots: HarnessSlotStore, listing: IndexListing): void {
  const name = listing.name ?? null
  slots.set(EXTENSION_SOURCES, (prev): Loaded<ExtensionSourcesView> => {
    if (!prev.value) return prev
    let changed = false
    const indexes = prev.value.indexes.map((status) => {
      if (
        status.subscription.url !== listing.url ||
        // The listing is named by the user's name then, not the index's.
        named(status.subscription.name) ||
        (status.indexName ?? null) === name
      ) {
        return status
      }
      changed = true
      return { ...status, indexName: name }
    })
    return changed ? { ...prev, value: { ...prev.value, indexes } } : prev
  })
}

/** Read the sources once, if nobody has yet. */
export function ensureExtensionSources(slots: HarnessSlotStore): void {
  if (slots.get(EXTENSION_SOURCES).phase === "idle") {
    void reloadExtensionSources(slots)
  }
}

/** A write answered the whole sources view: take it, and drop any read
 *  still on its way (it started before the write). */
export function applyExtensionSources(
  slots: HarnessSlotStore,
  value: ExtensionSourcesView
): void {
  const request = newRequest()
  slots.set(
    EXTENSION_SOURCES,
    (): Loaded<ExtensionSourcesView> => ({
      phase: "ready",
      value,
      failure: null,
      request,
    })
  )
}

/** Read one index's entries for the discovery page. The same index already
 *  read is not asked again unless `force`. */
export async function loadIndexEntries(
  slots: HarnessSlotStore,
  url: string,
  force = false
): Promise<void> {
  if (!extensionsOn()) return
  const shown = slots.get(DISCOVER_INDEX_ENTRIES)
  if (
    !force &&
    shown.url === url &&
    (shown.phase === "ready" || shown.phase === "loading")
  ) {
    return
  }
  const request = newRequest()
  slots.set(
    DISCOVER_INDEX_ENTRIES,
    (prev): IndexEntriesState =>
      prev.url === url
        ? { ...prev, phase: "loading", request }
        : { url, phase: "loading", value: null, failure: null, request }
  )
  const current = () => {
    const state = slots.get(DISCOVER_INDEX_ENTRIES)
    return state.request === request && state.url === url
  }
  try {
    const value = await getExtensionIndexEntries(url)
    noteIndexName(slots, value)
    if (!current()) return
    slots.set(
      DISCOVER_INDEX_ENTRIES,
      (prev): IndexEntriesState => ({
        ...prev,
        phase: "ready",
        value,
        failure: null,
      })
    )
  } catch (error) {
    if (!current()) return
    slots.set(
      DISCOVER_INDEX_ENTRIES,
      (prev): IndexEntriesState => ({
        ...prev,
        phase: "error",
        failure: extFailureOf(error),
      })
    )
  }
}

/** `refreshedOrigin` stopped because its asker went away. Not a failure to
 *  show. */
export class PreviewAbandoned extends Error {
  constructor() {
    super("preview abandoned")
    this.name = "PreviewAbandoned"
  }
}

/** Fetch one index again on the backend; its fetch failure is thrown. */
async function fetchIndexAgain(url: string): Promise<void> {
  const statuses = await refreshExtensionIndexes(url)
  const failed = statuses.find(
    (status) => status.subscription.url === url && status.error
  )?.error
  if (failed) throw new Error(failed)
}

/**
 * Discover's Refresh with an index listed: fetch the index again on the
 * backend, then read its entries. A failed fetch is said on the list, which
 * keeps what it showed.
 */
export async function refreshIndexEntries(
  slots: HarnessSlotStore,
  url: string
): Promise<void> {
  if (!extensionsOn()) return
  const request = newRequest()
  slots.set(
    DISCOVER_INDEX_ENTRIES,
    (prev): IndexEntriesState =>
      prev.url === url
        ? { ...prev, phase: "loading", request }
        : { url, phase: "loading", value: null, failure: null, request }
  )
  try {
    await fetchIndexAgain(url)
  } catch (error) {
    const state = slots.get(DISCOVER_INDEX_ENTRIES)
    if (state.request !== request || state.url !== url) return
    slots.set(
      DISCOVER_INDEX_ENTRIES,
      (prev): IndexEntriesState => ({
        ...prev,
        phase: "error",
        failure: extFailureOf(error),
      })
    )
    return
  }
  const state = slots.get(DISCOVER_INDEX_ENTRIES)
  if (state.request !== request || state.url !== url) return
  if (!extensionsOn()) {
    // Switched off meanwhile: leave the slot readable again, not loading.
    slots.set(
      DISCOVER_INDEX_ENTRIES,
      (prev): IndexEntriesState => ({
        ...prev,
        phase: prev.value ? "ready" : "idle",
      })
    )
    return
  }
  await loadIndexEntries(slots, url, true)
}

/** "Check now": ask the backend about one extension, keep its answer for
 *  the detail, and read the list again (its rows carry the result too). */
export async function checkExtensionUpdatesNow(
  slots: HarnessSlotStore,
  id: ExtensionId
): Promise<void> {
  if (!extensionsOn()) return
  const request = newRequest()
  slots.set(
    EXTENSION_UPDATE_CHECKS,
    (prev): Readonly<Record<string, UpdateCheckState>> => ({
      ...prev,
      [id]: {
        phase: "checking",
        status: prev[id]?.status ?? null,
        message: null,
        request,
      },
    })
  )
  const current = () =>
    slots.get(EXTENSION_UPDATE_CHECKS)[id]?.request === request
  let next: UpdateCheckState
  try {
    const results = await checkExtensionUpdates(id)
    const status = results.find((result) => result.id === id) ?? null
    const failed = status?.error ?? null
    next = {
      phase: failed ? "error" : "done",
      status,
      message: failed,
      request,
    }
  } catch (error) {
    next = {
      phase: "error",
      status: null,
      message: extMessageOf(error),
      request,
    }
  }
  if (!current()) return
  slots.set(
    EXTENSION_UPDATE_CHECKS,
    (prev): Readonly<Record<string, UpdateCheckState>> => ({
      ...prev,
      [id]: next,
    })
  )
  void reloadExtensions(slots)
}

// ---------------------------------------------------------------------------
// Previews
// ---------------------------------------------------------------------------

/** How a staged preview came about, so "preview again" can ask the same
 *  question after the backend refused to install it. */
export type PreviewOrigin =
  | { kind: "source"; spec: SourceSpec }
  | { kind: "update"; id: ExtensionId }

// By preview id. Ids are fresh for every preview; an entry goes when its
// dialog closes.
const previewOrigins = new Map<string, PreviewOrigin>()

export function previewOriginOf(previewId: string): PreviewOrigin | null {
  return previewOrigins.get(previewId) ?? null
}

export function forgetPreviewOrigin(previewId: string): void {
  previewOrigins.delete(previewId)
}

/** What staging a preview came to. */
export type StageResult =
  | { kind: "staged"; staged: InstallPreviewResponse }
  /** An update was asked for and there is none. */
  | { kind: "upToDate"; version: string }

/**
 * Stage a preview: download, unpack and check on the backend
 * (`extensions_preview_install` for a source, `extensions_preview_update`
 * for an update), remembering how, for "preview again".
 */
/**
 * The origin to ask again after the backend refused a preview: an index
 * entry is looked up afresh in its index (the version it pointed at may be
 * the one that moved); every other origin is asked as it was.
 */
export async function refreshedOrigin(
  origin: PreviewOrigin,
  /** Whether to go on (the asker is still open, extensions still on):
   *  checked before every further request. */
  keepGoing: () => boolean = extensionsOn
): Promise<PreviewOrigin> {
  if (origin.kind !== "source" || origin.spec.kind !== "index") return origin
  const spec = origin.spec
  // Fetched again on the backend first: `extensions_index_entries` answers
  // from the last fetch.
  await fetchIndexAgain(spec.indexUrl)
  if (!keepGoing()) throw new PreviewAbandoned()
  const listing = await getExtensionIndexEntries(spec.indexUrl)
  const entry = listing.entries.find(
    (candidate) => candidate.entry.id === spec.expect.id
  )
  if (!entry?.latest) {
    throw new Error(
      `${spec.expect.id} is no longer in ${shownIndexUrl(spec.indexUrl)}`
    )
  }
  return { kind: "source", spec: entry.latest }
}

export async function stagePreview(
  origin: PreviewOrigin
): Promise<StageResult> {
  if (origin.kind === "source") {
    const staged = await previewInstall(origin.spec)
    previewOrigins.set(staged.previewId, origin)
    return { kind: "staged", staged }
  }
  const answer = await previewUpdate(origin.id)
  if (answer.kind === "upToDate") {
    return { kind: "upToDate", version: answer.version }
  }
  previewOrigins.set(answer.staged.previewId, origin)
  return { kind: "staged", staged: answer.staged }
}

// ---------------------------------------------------------------------------
// Dialogs
// ---------------------------------------------------------------------------

/**
 * The one dialog the section (or the discovery page's index list) has open.
 * The section's own slot rather than `MCP_HARNESS_DIALOG`: extensions do
 * not share the MCP dialogs' writing rules, and the section is the only one
 * that opens these (task card U1, "弹窗机制").
 */
export type ExtensionsDialog =
  | {
      kind: "installSource"
      id: number
      /** "Replace source": the extension whose source this replaces; a
       *  preview of another extension is refused. */
      replacing: ExtensionId | null
    }
  | { kind: "preview"; id: number; staged: InstallPreviewResponse }
  | {
      kind: "uninstall"
      id: number
      item: ExtensionListItem
      dataBytes: number | null
    }
  | { kind: "sources"; id: number }
  | {
      kind: "devLink"
      id: number
      relink: { id: ExtensionId; path: string } | null
    }

export const EXTENSIONS_DIALOG = defineHarnessSlot<ExtensionsDialog | null>(
  "extensions",
  () => null
)

let lastDialog = 0
const newDialog = () => ++lastDialog

export function openInstallSourceDialog(
  slots: HarnessSlotStore,
  replacing: ExtensionId | null = null
): void {
  slots.set(EXTENSIONS_DIALOG, {
    kind: "installSource",
    id: newDialog(),
    replacing,
  })
}

export function openPreviewDialog(
  slots: HarnessSlotStore,
  staged: InstallPreviewResponse
): void {
  slots.set(EXTENSIONS_DIALOG, { kind: "preview", id: newDialog(), staged })
}

export function openUninstallDialog(
  slots: HarnessSlotStore,
  item: ExtensionListItem,
  dataBytes: number | null
): void {
  slots.set(EXTENSIONS_DIALOG, {
    kind: "uninstall",
    id: newDialog(),
    item,
    dataBytes,
  })
}

export function openSourcesDialog(slots: HarnessSlotStore): void {
  slots.set(EXTENSIONS_DIALOG, { kind: "sources", id: newDialog() })
}

export function openDevLinkDialog(
  slots: HarnessSlotStore,
  relink: { id: ExtensionId; path: string } | null = null
): void {
  slots.set(EXTENSIONS_DIALOG, { kind: "devLink", id: newDialog(), relink })
}

/** Close dialog `id` — not one opened since in its place. */
export function closeExtensionsDialog(
  slots: HarnessSlotStore,
  id: number
): void {
  slots.set(EXTENSIONS_DIALOG, (prev) => (prev?.id === id ? null : prev))
}
