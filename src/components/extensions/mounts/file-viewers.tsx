"use client"

/**
 * Extension viewers of files (plan §8.5 `fileViewers`, phase two): a file
 * matching a viewer's globs can open in the extension's frame panel. A
 * `writable` viewer edits through Codeg's editor buffer and save flow
 * (`fileViewer/read`, `fileViewer/write` frame calls, checked against the
 * buffer revision), never the disk directly.
 *
 * - Matching: every enabled extension's `mounts.fileViewers`, by glob over
 *   the file's path relative to the workspace folder that owns it (a file in
 *   no folder matches nothing). Only a text file tab: not an image, a PDF,
 *   an office document, a browser tab or a diff.
 * - Choosing: the file header's "open with" menu
 *   ({@link ExtensionFileViewerSwitch}) records a choice per tab, in memory
 *   ({@link setFileViewerChoice}); Codeg's own view is the default and a
 *   viewer never takes over by itself. A choice whose extension is gone or
 *   whose viewer no longer matches shows Codeg's view again. Choices of tabs
 *   that are closed are dropped (`subscribeOpenFileTabs`).
 * - Showing: {@link ExtensionFileViewer} renders the viewer's frame panel and
 *   answers its two calls in this window ({@link answerFileViewerCall}).
 *
 * The file header imports this module on every render path, so the frame
 * host and the window context (which bring the tab store and its
 * subscriptions) load only once a viewer is shown (`FileViewerFrame`).
 */

import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useSyncExternalStore,
} from "react"
import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { AlertCircle, FileCode2, Loader2, Puzzle } from "lucide-react"
import { loader } from "@monaco-editor/react"

import { ExtensionIcon } from "@/components/extensions/extension-icon"
import {
  MountFrameCallsProvider,
  type MountFrameCallHandler,
  type MountFrameMethod,
} from "@/components/extensions/mounts/frame-calls"
import type { ExtensionPanelRenderProps } from "@/components/extensions/panel-props"
import {
  useEnabledExtensions,
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  isFileTabLoaded,
  subscribeOpenFileTabs,
  useWorkspaceActions,
  useWorkspaceFileTabs,
  type FileTabBuffer,
  type FileTabBufferUpdate,
  type FileWorkspaceTab,
} from "@/contexts/workspace-context"
import { EXT_ERROR_CODES, type ExtErrorName } from "@/lib/extensions/errors"
import { formatExtensionKey, formatPanelKey } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtError,
  ExtensionContributions,
  FileViewerContribution,
  FileViewerDocument,
  FileViewerWriteParams,
  FileViewerWriteResult,
  InstanceId,
  MountDeclarations,
} from "@/lib/extensions/types.gen"
import { findOwningFolder } from "@/lib/file-open-target"
import { isOfficePreviewable } from "@/lib/language-detect"
import { buildMonacoModelPath } from "@/lib/monaco-model-path"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

export interface ExtensionFileViewerChoice {
  instance: InstanceId
  viewer: FileViewerContribution
}

// ---------------------------------------------------------------------------
// Globs
// ---------------------------------------------------------------------------

/** Each `{` of `pattern` that has a matching `}`, and that `}`'s index. */
function bracePairs(pattern: string): Map<number, number> {
  const pairs = new Map<number, number>()
  const open: number[] = []
  for (let i = 0; i < pattern.length; i += 1) {
    if (pattern[i] === "{") {
      open.push(i)
    } else if (pattern[i] === "}") {
      const start = open.pop()
      if (start !== undefined) pairs.set(start, i)
    }
  }
  return pairs
}

/** One piece of a glob, as read left to right. */
type GlobToken =
  | { kind: "char"; char: string }
  /** `?`: one character other than `/`. */
  | { kind: "segment" }
  /** `*`: any run of characters other than `/`. */
  | { kind: "segmentStar" }
  /** `**`: any run of characters. */
  | { kind: "anyStar" }
  /** `**` + `/`: any number of whole segments, none included. */
  | { kind: "dirs" }
  /** `{a,b}`: the alternatives' ranges of the pattern. */
  | { kind: "alt"; ranges: Array<[number, number]> }

/**
 * One state of a compiled glob: a Thompson automaton, simulated state set
 * by state set, so matching costs (path length × states) whatever the
 * pattern (no backtracking on `*a*a*a…`).
 */
type GlobState =
  | { kind: "match" }
  | { kind: "char"; char: string; next: number }
  | { kind: "segment"; next: number }
  | { kind: "any"; next: number }
  | { kind: "split"; next: number[] }

/** A compiled glob (see {@link compileGlob}). */
export interface CompiledGlob {
  readonly states: readonly GlobState[]
  readonly start: number
}

/** The state that accepts. */
const GLOB_MATCH = 0

class GlobBuilder {
  readonly states: GlobState[] = [{ kind: "match" }]

  constructor(
    private readonly pattern: string,
    private readonly pairs: ReadonlyMap<number, number>
  ) {}

  /** The start of `pattern[start..end)` followed by state `next`. */
  build(start: number, end: number, next: number): number {
    const tokens = this.tokens(start, end)
    let state = next
    for (let k = tokens.length - 1; k >= 0; k -= 1) {
      state = this.token(tokens[k], state)
    }
    return state
  }

  private add(state: GlobState): number {
    this.states.push(state)
    return this.states.length - 1
  }

  private tokens(start: number, end: number): GlobToken[] {
    const { pattern, pairs } = this
    const tokens: GlobToken[] = []
    let i = start
    while (i < end) {
      const char = pattern[i]
      if (char === "*") {
        if (i + 1 < end && pattern[i + 1] === "*") {
          i += 2
          while (i < end && pattern[i] === "*") i += 1
          if (i < end && pattern[i] === "/") {
            tokens.push({ kind: "dirs" })
            i += 1
          } else {
            tokens.push({ kind: "anyStar" })
          }
          continue
        }
        tokens.push({ kind: "segmentStar" })
        i += 1
        continue
      }
      if (char === "?") {
        tokens.push({ kind: "segment" })
        i += 1
        continue
      }
      const close = char === "{" ? pairs.get(i) : undefined
      if (close !== undefined) {
        // The comma-separated alternatives (with braces of their own).
        const ranges: Array<[number, number]> = []
        let from = i + 1
        let j = i + 1
        while (j < close) {
          const inner = pattern[j] === "{" ? pairs.get(j) : undefined
          if (inner !== undefined) {
            j = inner + 1
            continue
          }
          if (pattern[j] === ",") {
            ranges.push([from, j])
            from = j + 1
          }
          j += 1
        }
        ranges.push([from, close])
        tokens.push({ kind: "alt", ranges })
        i = close + 1
        continue
      }
      // Anything else, an unmatched `{` or `}` included, stands for itself.
      tokens.push({ kind: "char", char })
      i += 1
    }
    return tokens
  }

  private token(token: GlobToken, next: number): number {
    switch (token.kind) {
      case "char":
        return this.add({ kind: "char", char: token.char, next })
      case "segment":
        return this.add({ kind: "segment", next })
      case "segmentStar":
      case "anyStar": {
        const split = this.add({ kind: "split", next: [] })
        const step = this.add(
          token.kind === "segmentStar"
            ? { kind: "segment", next: split }
            : { kind: "any", next: split }
        )
        this.states[split] = { kind: "split", next: [step, next] }
        return split
      }
      case "dirs": {
        const slash = this.add({ kind: "char", char: "/", next })
        const any = this.token({ kind: "anyStar" }, slash)
        return this.add({ kind: "split", next: [any, next] })
      }
      default:
        // `alt`, the one kind left.
        return this.add({
          kind: "split",
          next: token.ranges.map(([from, to]) => this.build(from, to, next)),
        })
    }
  }
}

/** Adds `start` and every state reachable from it without input. */
function closeGlobStates(
  states: readonly GlobState[],
  set: Set<number>,
  start: number
): void {
  const stack = [start]
  for (let index = stack.pop(); index !== undefined; index = stack.pop()) {
    if (set.has(index)) continue
    set.add(index)
    const state = states[index]
    if (state.kind === "split") stack.push(...state.next)
  }
}

const GLOB_CACHE_LIMIT = 1024
const globCache = new Map<string, CompiledGlob>()

/**
 * `pattern` (a viewer's glob over the folder-relative path), compiled;
 * cached per pattern. Case-sensitive, over the whole path:
 *
 * - `**` crosses segments, and `**` + `/` also matches no segment at all
 *   (`**` + `/*.csv` matches `a.csv` and `x/y/a.csv`);
 * - `*` is anything within one segment, `?` one character of a segment;
 * - `{a,b}` is either alternative (nesting allowed);
 * - every other character, `[`, `]`, `\` and a `{` without its `}`
 *   included, matches itself;
 * - a leading `/` is dropped (the path is relative).
 */
export function compileGlob(pattern: string): CompiledGlob {
  const cached = globCache.get(pattern)
  if (cached) return cached
  const body = pattern.replace(/^\/+/, "")
  const builder = new GlobBuilder(body, bracePairs(body))
  const start = builder.build(0, body.length, GLOB_MATCH)
  const glob: CompiledGlob = { states: builder.states, start }
  if (globCache.size >= GLOB_CACHE_LIMIT) globCache.clear()
  globCache.set(pattern, glob)
  return glob
}

/** Whether the folder-relative `path` matches the glob `pattern`. */
export function globMatches(pattern: string, path: string): boolean {
  const { states, start } = compileGlob(pattern)
  let current = new Set<number>()
  closeGlobStates(states, current, start)
  for (let i = 0; i < path.length; i += 1) {
    const char = path[i]
    const next = new Set<number>()
    for (const index of current) {
      const state = states[index]
      switch (state.kind) {
        case "char":
          if (state.char === char) closeGlobStates(states, next, state.next)
          break
        case "segment":
          if (char !== "/") closeGlobStates(states, next, state.next)
          break
        case "any":
          closeGlobStates(states, next, state.next)
          break
        default:
          break
      }
    }
    if (next.size === 0) return false
    current = next
  }
  return current.has(GLOB_MATCH)
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/**
 * The snapshot's mount declarations of an extension. `mounts` reaches
 * `ExtensionContributions` through the regenerated `types.gen.ts` (CP2.0);
 * until then it is read through this widening.
 */
type ContributionsWithMounts = ExtensionContributions & {
  mounts?: MountDeclarations | null
}

function fileViewersOf(
  extension: ExtensionContributions
): readonly FileViewerContribution[] {
  return (extension as ContributionsWithMounts).mounts?.fileViewers ?? []
}

/** The tab fields that decide whether a viewer may show a tab. */
export type FileViewerTab = Pick<FileWorkspaceTab, "kind" | "language" | "path">

/**
 * The path the viewers match for `tab`, relative to the workspace folder
 * that owns it (`/`-separated, as `findOwningFolder` gives it), or `null`
 * when no viewer may show the tab: not a text file tab (an image, a PDF, an
 * office document, a browser tab, a diff), or a file in no folder.
 */
export function fileViewerPath(
  tab: FileViewerTab | null | undefined,
  folders: ReadonlyArray<{ id: number; path: string }>
): string | null {
  if (!tab || tab.kind !== "file" || !tab.path) return null
  if (tab.language === "image" || tab.language === "pdf") return null
  if (isOfficePreviewable(tab.path)) return null
  return folderRelativePath(tab.path, folders)
}

/** `absPath` relative to the folder that owns it, or `null`. */
export function folderRelativePath(
  absPath: string,
  folders: ReadonlyArray<{ id: number; path: string }>
): string | null {
  const owning = findOwningFolder(absPath, folders)
  return owning && owning.relPath !== "" ? owning.relPath : null
}

/** Every viewer of `extensions` with a pattern matching `path`, in order. */
export function matchFileViewers(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  path: string
): ExtensionFileViewerChoice[] {
  const matches: ExtensionFileViewerChoice[] = []
  for (const extension of extensions.values()) {
    for (const viewer of fileViewersOf(extension)) {
      if (viewer.patterns.some((pattern) => globMatches(pattern, path))) {
        matches.push({ instance: extension.instance, viewer })
      }
    }
  }
  return matches
}

/** The key a choice is recorded under: `ext:<instance>:<viewer id>`. */
export function fileViewerKey(choice: ExtensionFileViewerChoice): string {
  return formatExtensionKey(choice.instance, choice.viewer.id)
}

const NO_VIEWERS: ExtensionFileViewerChoice[] = []

/** The viewers whose patterns match `path` (relative to the folder). */
export function useExtensionFileViewers(
  path: string | null
): ExtensionFileViewerChoice[] {
  // `null` while the switch is off: nothing is matched then.
  const extensions = useEnabledExtensions()
  return useMemo(() => {
    if (!extensions || !path) return NO_VIEWERS
    const matches = matchFileViewers(extensions, path)
    return matches.length > 0 ? matches : NO_VIEWERS
  }, [extensions, path])
}

// ---------------------------------------------------------------------------
// The choice of each tab (in memory, this window only)
// ---------------------------------------------------------------------------

const choices = new Map<string, string>()
const choiceListeners = new Set<() => void>()

function emitChoices(): void {
  for (const listener of [...choiceListeners]) listener()
}

function subscribeChoices(listener: () => void): () => void {
  choiceListeners.add(listener)
  return () => {
    choiceListeners.delete(listener)
  }
}

/**
 * Shows tab `tabId` in the viewer recorded as `key` ({@link fileViewerKey}),
 * or in Codeg's own view for `null`.
 */
export function setFileViewerChoice(tabId: string, key: string | null): void {
  if ((choices.get(tabId) ?? null) === key) return
  if (key === null) {
    choices.delete(tabId)
  } else {
    choices.set(tabId, key)
    watchOpenTabs()
  }
  emitChoices()
}

let openTabsSubscription: (() => void) | null = null

/**
 * From the first choice on, the workspace tells this store which tabs are
 * open, whatever panes are mounted: a closed tab's choice goes, so opening
 * the file again shows Codeg's view.
 */
function watchOpenTabs(): void {
  if (openTabsSubscription) return
  openTabsSubscription = subscribeOpenFileTabs((openTabIds) =>
    pruneFileViewerChoices(openTabIds)
  )
}

/** The viewer key recorded for `tabId`, or `null` (Codeg's own view). */
export function getFileViewerChoice(tabId: string): string | null {
  return choices.get(tabId) ?? null
}

/** Drops the choices of every tab not in `openTabIds`. */
export function pruneFileViewerChoices(openTabIds: Iterable<string>): void {
  if (choices.size === 0) return
  const open = new Set(openTabIds)
  let changed = false
  for (const tabId of [...choices.keys()]) {
    if (!open.has(tabId)) {
      choices.delete(tabId)
      changed = true
    }
  }
  if (changed) emitChoices()
}

/** Forgets every choice (tests). */
export function resetFileViewerChoices(): void {
  if (choices.size === 0) return
  choices.clear()
  emitChoices()
}

/** The viewer key recorded for `tabId` (re-renders when it changes). */
export function useFileViewerChoice(tabId: string | null): string | null {
  return useSyncExternalStore(
    subscribeChoices,
    () => (tabId === null ? null : getFileViewerChoice(tabId)),
    () => null
  )
}

/** What the file header and the file panel know about a tab's viewers. */
export interface FileTabViewers {
  /** The folder-relative path the viewers match, when one may show it. */
  path: string | null
  /** The viewers matching it, in order (none while the switch is off). */
  viewers: readonly ExtensionFileViewerChoice[]
  /**
   * The viewer the tab is shown in, or `null` for Codeg's own view: also
   * when the chosen viewer's extension is gone or it no longer matches.
   */
  chosen: ExtensionFileViewerChoice | null
}

/** The viewers of `tab` and its current choice. */
export function useFileTabViewers(
  tab: (FileViewerTab & { id: string }) | null | undefined
): FileTabViewers {
  const extensions = useEnabledExtensions()
  const allFolders = useAppWorkspaceStore((state) => state.allFolders)
  const tabId = tab?.id ?? null
  const kind = tab?.kind ?? null
  const language = tab?.language ?? null
  const absPath = tab?.path ?? null
  const enabled = extensions !== null
  const path = useMemo(
    () =>
      enabled && kind !== null && language !== null
        ? fileViewerPath({ kind, language, path: absPath }, allFolders)
        : null,
    [enabled, kind, language, absPath, allFolders]
  )
  const viewers = useExtensionFileViewers(path)
  const chosenKey = useFileViewerChoice(tabId)
  const chosen = useMemo(
    () =>
      chosenKey === null
        ? null
        : (viewers.find((choice) => fileViewerKey(choice) === chosenKey) ??
          null),
    [viewers, chosenKey]
  )
  return useMemo(() => ({ path, viewers, chosen }), [path, viewers, chosen])
}

// ---------------------------------------------------------------------------
// The "open with" menu (file header)
// ---------------------------------------------------------------------------

/** The radio value of Codeg's own view (viewer keys all start `ext:`). */
const CODEG_VIEW = "codeg"

export interface ExtensionFileViewerSwitchProps {
  /** The file tab the menu switches. */
  tabId: string
  /** {@link useFileTabViewers} of that tab. */
  viewers: FileTabViewers
  /** The header's icon button look. */
  className?: string
}

/**
 * The file header's "open with" menu: Codeg's own view and every matching
 * viewer. Renders nothing while no viewer matches (or the switch is off).
 */
export function ExtensionFileViewerSwitch({
  tabId,
  viewers,
  className,
}: ExtensionFileViewerSwitchProps) {
  const t = useTranslations("extensions.B5")
  const extensions = useEnabledExtensions()
  const text = useExtensionText()
  const extensionName = useExtensionName()

  if (!extensions || viewers.viewers.length === 0) return null

  const items = viewers.viewers.map((choice) => {
    const extension = extensions.get(choice.instance) ?? null
    return {
      key: fileViewerKey(choice),
      title: text(choice.viewer.title).trim() || choice.viewer.id,
      extension,
      name: extension ? extensionName(extension) : choice.instance,
    }
  })
  const titleCounts = new Map<string, number>()
  for (const item of items) {
    titleCounts.set(item.title, (titleCounts.get(item.title) ?? 0) + 1)
  }
  const chosenKey = viewers.chosen ? fileViewerKey(viewers.chosen) : null
  const chosenItem = items.find((item) => item.key === chosenKey) ?? null
  const label = t("openWith")

  const icon = (extension: ExtensionContributions | null) =>
    extension ? (
      <ExtensionIcon
        icon={extension.icon}
        extension={extension}
        fallback={Puzzle}
        className="size-4"
      />
    ) : (
      <Puzzle aria-hidden className="size-4" />
    )

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          className={cn(className, chosenItem && "text-primary")}
          aria-label={label}
          title={
            chosenItem ? t("openedWith", { viewer: chosenItem.title }) : label
          }
        >
          {icon(chosenItem?.extension ?? null)}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-auto min-w-48 max-w-80">
        <DropdownMenuLabel>{label}</DropdownMenuLabel>
        <DropdownMenuRadioGroup
          value={chosenItem?.key ?? CODEG_VIEW}
          onValueChange={(value) =>
            setFileViewerChoice(tabId, value === CODEG_VIEW ? null : value)
          }
        >
          <DropdownMenuRadioItem value={CODEG_VIEW}>
            <FileCode2 aria-hidden />
            {t("codegView")}
          </DropdownMenuRadioItem>
          {items.map((item) => (
            <DropdownMenuRadioItem
              key={item.key}
              value={item.key}
              title={t("fromExtension", { name: item.name })}
            >
              {icon(item.extension)}
              <span className="min-w-0 truncate">{item.title}</span>
              {(titleCounts.get(item.title) ?? 0) > 1 ? (
                <span className="min-w-0 truncate text-xs text-muted-foreground">
                  {item.name}
                </span>
              ) : null}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

// ---------------------------------------------------------------------------
// The calls of a viewer's frame panel
// ---------------------------------------------------------------------------

/** What {@link answerFileViewerCall} works on: one tab's buffer. */
export interface FileViewerCallTarget {
  tabId: string
  /** The viewer's declaration says `writable`. */
  writable: boolean
  /** `fileTabBuffer`: read when the call comes in, never cached. */
  buffer: (tabId: string) => FileTabBuffer | null
  /** `tryUpdateFileTabContent`. */
  tryUpdate: (
    tabId: string,
    baseRevision: number,
    content: string
  ) => Promise<FileTabBufferUpdate>
  /** `saveFileTab`, without `force`. */
  save: (tabId: string) => Promise<boolean>
  /** The workspace folders, for the folder-relative path. */
  folders: () => ReadonlyArray<{ id: number; path: string }>
}

function extError(name: ExtErrorName, message: string): ExtError {
  return { code: EXT_ERROR_CODES[name], message }
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
}

/** Why `tryUpdateFileTabContent` refused, as the frame is told. */
const WRITE_REFUSALS: Record<
  Extract<FileTabBufferUpdate, { ok: false }>["reason"],
  [ExtErrorName, string]
> = {
  conflict: ["conflict", "The file changed since that revision; read it again"],
  readonly: ["invalidState", "The file is read-only"],
  loading: ["invalidState", "The file is being reloaded; read it again"],
  unloaded: ["invalidState", "Codeg could not read the file"],
  missing: ["notFound", "The file is no longer open in this view"],
}

/** `fileViewer/write`'s params, checked; `null` when malformed. */
function writeParams(params: unknown): Required<FileViewerWriteParams> | null {
  if (!isPlainObject(params)) return null
  const { content, baseRevision, save } = params
  if (typeof content !== "string") return null
  if (
    typeof baseRevision !== "number" ||
    !Number.isSafeInteger(baseRevision) ||
    baseRevision < 0
  ) {
    return null
  }
  if (save !== undefined && typeof save !== "boolean") return null
  return { content, baseRevision, save: save === true }
}

/**
 * Answers one mount call of a file viewer's frame panel, from the tab's
 * editor buffer. Rejects with an `ExtError`:
 *
 * - `fileViewer/read` → the buffer's text (unsaved edits included), its
 *   revision, and whether this viewer may write; `notFound` once the tab is
 *   gone.
 * - `fileViewer/write` → `capabilityDenied` for a viewer that is not
 *   `writable`; `invalidParams` for malformed params; `invalidState` for a
 *   read-only file, or while the file reloads; `conflict` when
 *   `baseRevision` is not the current revision (the buffer is untouched:
 *   read again); else the text goes into the buffer as an edit would (the
 *   tab turns dirty) and, with `save`, through Codeg's save flow (never
 *   forced: a file changed on disk meanwhile gets the usual conflict
 *   prompt). A failed save rejects with `unavailable`; the new text stays
 *   in the buffer.
 * - anything else → `methodNotFound`.
 */
export async function answerFileViewerCall(
  target: FileViewerCallTarget,
  method: MountFrameMethod,
  params: unknown
): Promise<FileViewerDocument | FileViewerWriteResult> {
  if (method === "fileViewer/read") {
    if (params !== undefined && params !== null && !isPlainObject(params)) {
      throw extError("invalidParams", "fileViewer/read takes no params")
    }
    const buffer = target.buffer(target.tabId)
    const path = buffer
      ? folderRelativePath(buffer.path, target.folders())
      : null
    if (!buffer || path === null) {
      throw extError("notFound", "The file is no longer open in this view")
    }
    if (!buffer.loaded) {
      throw extError("invalidState", "Codeg could not read the file")
    }
    return {
      path,
      content: buffer.content,
      revision: buffer.revision,
      writable: target.writable && !buffer.readonly,
    }
  }

  if (method === "fileViewer/write") {
    if (!target.writable) {
      throw extError(
        "capabilityDenied",
        "This file viewer is not declared writable"
      )
    }
    const write = writeParams(params)
    if (!write) {
      throw extError(
        "invalidParams",
        "fileViewer/write takes { content: string, baseRevision: a non-negative integer, save?: boolean }"
      )
    }
    const update = await target.tryUpdate(
      target.tabId,
      write.baseRevision,
      write.content
    )
    if (!update.ok) {
      const [name, message] = WRITE_REFUSALS[update.reason]
      throw extError(name, message)
    }
    if (write.save) {
      const saved = await target.save(target.tabId)
      if (!saved) {
        throw extError(
          "unavailable",
          "The text is in the editor, but Codeg could not save the file"
        )
      }
    }
    return { revision: update.revision }
  }

  throw extError("methodNotFound", `A file viewer does not serve ${method}`)
}

// ---------------------------------------------------------------------------
// The viewer itself (file panel)
// ---------------------------------------------------------------------------

/**
 * The viewer's frame panel, shown with the window's panel context (the
 * same one every other extension panel gets). Loaded on first use.
 */
const FileViewerFrame = lazy(async () => {
  const [{ ExtensionFramePanel }, { useExtensionPanelContext }] =
    await Promise.all([
      import("@/components/extensions/frame"),
      import("@/components/extensions/panel-context"),
    ])
  function FileViewerFramePanel(
    props: Omit<ExtensionPanelRenderProps, "context">
  ) {
    const context = useExtensionPanelContext()
    return <ExtensionFramePanel {...props} context={context} />
  }
  return { default: FileViewerFramePanel }
})

export interface ExtensionFileViewerProps {
  /** The file tab's id (its editor buffer). */
  tabId: string
  /** The chosen viewer. */
  choice: ExtensionFileViewerChoice
}

/** A file shown in an extension's frame panel. */
export function ExtensionFileViewer({
  tabId,
  choice,
}: ExtensionFileViewerProps) {
  const enabled = useExtensionUiEnabled()
  const t = useTranslations("extensions.B5")
  const extensions = useEnabledExtensions()
  const { allFileTabs, fileTabs } = useWorkspaceFileTabs()
  const { fileTabBuffer, tryUpdateFileTabContent, saveFileTab } =
    useWorkspaceActions()

  const writable = choice.viewer.writable === true
  const extension = extensions?.get(choice.instance) ?? null
  const panelKey = formatPanelKey(choice.instance, choice.viewer.panel)
  // The manifest check makes it a frame panel of the same extension.
  const view = extension?.panels.find((panel) => panel.key === panelKey) ?? null

  // Codeg's editor keeps this tab's Monaco model while the viewer is shown
  // and does not reload it when it comes back: bring it up to the buffer
  // (the viewer's edits included) when the viewer goes. After the commit
  // that unmounts the viewer has been applied everywhere (this cleanup runs
  // before the workspace takes in the commit's tabs), and before the editor
  // that comes back has been created (it waits for Monaco's loader).
  useEffect(
    () => () => {
      queueMicrotask(() => syncRetainedEditorModel(tabId, fileTabBuffer(tabId)))
    },
    [tabId, fileTabBuffer]
  )

  // Every call reads the buffer as it is then (see `answerFileViewerCall`).
  const handler = useCallback<MountFrameCallHandler>(
    (method, params) =>
      answerFileViewerCall(
        {
          tabId,
          writable,
          buffer: fileTabBuffer,
          tryUpdate: tryUpdateFileTabContent,
          save: (id) => saveFileTab(id),
          folders: () => useAppWorkspaceStore.getState().allFolders,
        },
        method,
        params
      ),
    [tabId, writable, fileTabBuffer, tryUpdateFileTabContent, saveFileTab]
  )

  if (!enabled) return null
  // All open tabs, not only the strip's current scope.
  const tab =
    (allFileTabs ?? fileTabs).find((candidate) => candidate.id === tabId) ??
    null
  if (!tab || tab.kind !== "file") return null
  // The frame starts once the buffer holds the file's text. A reload keeps
  // the frame (its reads see the text the buffer still has).
  const loadingNote = (
    <ViewerNote icon={<Loader2 className="size-4 animate-spin" aria-hidden />}>
      {t("loading")}
    </ViewerNote>
  )
  if (!isFileTabLoaded(tab)) {
    // A load or save failed (a load failure's message is in the buffer, not
    // the file's text; Codeg's editor shows which), or the text is on its
    // way (a first load, or a refetch of an emptied or outdated buffer).
    const failed =
      !tab.loading && (tab.etag == null || tab.saveState === "error")
    if (!failed) return loadingNote
    return (
      <ViewerNote icon={<AlertCircle className="size-4" aria-hidden />}>
        {t("loadFailed")}
      </ViewerNote>
    )
  }
  if (!extension || !view || view.panel.ui !== "frame") {
    return <ViewerNote>{t("unavailable")}</ViewerNote>
  }
  return (
    <MountFrameCallsProvider handler={handler}>
      <Suspense fallback={loadingNote}>
        <FileViewerFrame
          key={`${extension.activation}:${view.key}`}
          view={view}
          extension={extension}
          placement="page"
        />
      </Suspense>
    </MountFrameCallsProvider>
  )
}

/**
 * Brings the Monaco model Codeg's editor kept for `tabId` (if Monaco is
 * loaded and the model is still there) up to the buffer's text, as one
 * undoable edit. Called once the viewer's unmounting commit is in
 * `fileTabsRef`, so the text is the committed one.
 */
function syncRetainedEditorModel(
  tabId: string,
  buffer: FileTabBuffer | null
): void {
  if (!buffer) return
  const monaco = loader.__getMonacoInstance()
  if (!monaco) return
  const model = monaco.editor.getModel(
    monaco.Uri.parse(buildMonacoModelPath(buffer.path, tabId))
  )
  if (!model || model.isDisposed()) return
  if (buffer.loading) {
    // A load is in flight (a retry may have emptied the buffer): the text
    // the editor should show is not known yet. Drop the kept model instead,
    // so the editor makes a fresh one from the settled text when it mounts.
    if (!model.isAttachedToEditor()) model.dispose()
    return
  }
  // Otherwise whatever the committed buffer holds (a fresh model would be
  // made from it too), the error state included: after a failed save it
  // holds the edits that were not saved.
  if (model.getValue() === buffer.content) return
  model.pushEditOperations(
    [],
    [{ range: model.getFullModelRange(), text: buffer.content }],
    () => null
  )
}

function ViewerNote({
  icon,
  children,
}: {
  icon?: ReactNode
  children: ReactNode
}) {
  return (
    <div
      role="status"
      className="flex h-full min-h-0 flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground"
    >
      {icon}
      {children}
    </div>
  )
}
