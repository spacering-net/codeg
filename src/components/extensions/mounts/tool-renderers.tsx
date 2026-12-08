"use client"

/**
 * Extension renderers of tool calls (plan §8.5 `toolRenderers`, phase
 * two): for a call matching a renderer (tool name or kind, running and/or
 * completed), the extension answers `keep`, `omit` or `replace` with a
 * json-render spec. Display only: the agent's result never changes. A
 * completed row is asked again when the extension's settings change.
 *
 * Owner after K2: B2 (with its wiring in `activity-timeline.tsx`).
 *
 * Asking: every enabled extension with a matching renderer, in the
 * extensions' order (`selectExtensionList`), one at a time; the first
 * answer that is not `keep` decides. An error, a malformed answer or no
 * answer at all counts as `keep` (logged, never a toast). No matching
 * renderer: no request at all.
 *
 * Caching: one answer per (conversation, tool call, phase, instance,
 * activation, renderer, settings tick), module-wide, so re-rendering a row
 * (or the same call in another view) asks nothing again. The running
 * phase is asked once, when the row first shows running; its answer is
 * dropped once the call completes (a new phase, a new question). The
 * settings tick of an instance moves on `extensions://installs-changed`
 * for it (settings writes announce it), or for every instance when the
 * event names none: the rows showing ask again. A new activation of the
 * extension (reload, update) is a new key as well.
 */

import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"

import { ExtensionPanel } from "@/components/extensions/declarative-panel"
import {
  displayPanelView,
  mountsOf,
} from "@/components/extensions/mounts/timeline-items"
import { useExtensionPanelContext } from "@/components/extensions/panel-context"
import {
  useEnabledExtensions,
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import { Button } from "@/components/ui/button"
import type { StepStatus, ToolStepKind } from "@/lib/activity/types"
import { contribRequest, onInstallsChanged } from "@/lib/extensions/api"
import type {
  ActivationId,
  ExtensionContributions,
  InstanceId,
  PanelSpec,
  ToolRenderCall,
  ToolRenderInput,
  ToolRenderPhase,
  ToolRenderResult,
} from "@/lib/extensions/types.gen"
import { selectExtensionList } from "@/stores/extensions-store"

export interface ExtensionToolCallInfo {
  conversationId: number
  toolCallId: string
  /** The tool's name, when the agent gave one. */
  name: string | null
  /** Codeg's tool kind (`read`, `edit`, `command`, …). */
  kind: string
  title: string
  status: string
  /** The call's input. A string is the input's JSON text as the agent sent
   *  it (cut to 16 KB like the events' `rawInput`); any other value is sent
   *  as its JSON. */
  rawInput?: unknown
  output?: string | null
}

/** Which extension answered, and how (never `keep`: that is `null`). */
export interface ExtensionToolRenderAnswer {
  instance: InstanceId
  result: Exclude<ToolRenderResult, { kind: "keep" }>
}

/** `codeg_extension::events::MAX_EVENT_RAW_INPUT_BYTES`; the output is cut
 *  to the same 16 KB (`ToolRenderCall`). */
const MAX_TOOL_FIELD_BYTES = 16 * 1024

/** How many answers the module keeps (the oldest go first). */
const MAX_CACHED_ANSWERS = 2_000

// ---------------------------------------------------------------------------
// Codeg's tool kinds and statuses in the contract's words
// ---------------------------------------------------------------------------

/** The contract's tool kinds (`ToolRendererContribution.kinds`). */
export type ContractToolKind =
  | "read"
  | "edit"
  | "command"
  | "search"
  | "fetch"
  | "mcp"
  | "think"
  | "other"

/** Codeg's finer step kinds folded into the contract's. No step kind is a
 *  `think`: thoughts are not tool calls in the timeline. */
const CONTRACT_TOOL_KINDS: Record<ToolStepKind, ContractToolKind> = {
  read: "read",
  glob: "read",
  list: "read",
  search: "search",
  "web-search": "search",
  fetch: "fetch",
  memory: "other",
  command: "command",
  "shell-session": "command",
  script: "command",
  monitor: "command",
  network: "other",
  edit: "edit",
  mcp: "mcp",
  workbench: "mcp",
  generic: "other",
  skill: "other",
  todo: "other",
  agent: "other",
  "collab-agent": "other",
  delegation: "other",
  "delegation-status": "other",
  "delegation-cancel": "other",
  "delegation-resume": "other",
  goal: "other",
  "plan-mode": "other",
  question: "other",
  feedback: "other",
  compaction: "other",
  completion: "other",
}

/** A step kind as the contract names it. */
export function contractToolKind(kind: ToolStepKind): ContractToolKind {
  return CONTRACT_TOOL_KINDS[kind] ?? "other"
}

/** A step status as the contract names it: `pending`, `in_progress`,
 *  `completed` or `failed`. */
export function contractToolStatus(status: StepStatus): string {
  switch (status) {
    case "pending":
      return "pending"
    case "running":
    case "awaiting":
      return "in_progress"
    case "succeeded":
      return "completed"
    case "failed":
    case "rejected":
    case "cancelled":
      return "failed"
  }
}

/** The phase a contract status is in, or `null` for one it does not name. */
export function toolRenderPhase(status: string): ToolRenderPhase | null {
  switch (status) {
    case "pending":
    case "in_progress":
      return "running"
    case "completed":
    case "failed":
      return "completed"
    default:
      return null
  }
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

interface MatchedRenderer {
  instance: InstanceId
  activation: ActivationId
  renderer: string
}

const NO_RENDERERS: readonly MatchedRenderer[] = []

function toolNameMatches(pattern: string, name: string | null): boolean {
  if (name === null) return false
  return pattern.endsWith("*")
    ? name.startsWith(pattern.slice(0, -1))
    : name === pattern
}

/** Each extension's first renderer that takes the call, in the extensions'
 *  order. */
function matchingRenderers(
  extensions: readonly ExtensionContributions[],
  name: string | null,
  kind: string,
  phase: ToolRenderPhase
): readonly MatchedRenderer[] {
  const matched: MatchedRenderer[] = []
  for (const extension of extensions) {
    const renderer = mountsOf(extension)?.toolRenderers?.find(
      (candidate) =>
        (candidate.phases === undefined ||
          candidate.phases.length === 0 ||
          candidate.phases.includes(phase)) &&
        ((candidate.tools ?? []).some((tool) => toolNameMatches(tool, name)) ||
          (candidate.kinds ?? []).includes(kind))
    )
    if (renderer) {
      matched.push({
        instance: extension.instance,
        activation: extension.activation,
        renderer: renderer.id,
      })
    }
  }
  return matched.length > 0 ? matched : NO_RENDERERS
}

// ---------------------------------------------------------------------------
// Settings ticks (`extensions://installs-changed`)
// ---------------------------------------------------------------------------

interface Ticks {
  /** Moves when an event names no instance. */
  all: number
  byInstance: ReadonlyMap<InstanceId, number>
}

let ticks: Ticks = { all: 0, byInstance: new Map() }
const tickListeners = new Set<() => void>()

function subscribeTicks(listener: () => void): () => void {
  tickListeners.add(listener)
  return () => {
    tickListeners.delete(listener)
  }
}

function getTicks(): Ticks {
  return ticks
}

function bumpTicks(instance: InstanceId | null | undefined): void {
  if (instance) {
    const byInstance = new Map(ticks.byInstance)
    byInstance.set(instance, (byInstance.get(instance) ?? 0) + 1)
    ticks = { all: ticks.all, byInstance }
  } else {
    ticks = { all: ticks.all + 1, byInstance: ticks.byInstance }
  }
  for (const listener of [...tickListeners]) listener()
}

function tickOf(current: Ticks, instance: InstanceId): string {
  return `${current.all}.${current.byInstance.get(instance) ?? 0}`
}

/** One `installs-changed` subscription for every row that has a matching
 *  renderer; the last one to go ends it. */
let installsHolders = 0
let installsGeneration = 0
let installsUnsubscribe: (() => void) | null = null

function holdInstallsSubscription(): () => void {
  installsHolders += 1
  if (installsHolders === 1) {
    const generation = ++installsGeneration
    void (async () => {
      try {
        const unsubscribe = await onInstallsChanged((payload) => {
          bumpTicks(payload.instance)
        })
        if (generation !== installsGeneration || installsHolders === 0) {
          unsubscribe()
          return
        }
        installsUnsubscribe = unsubscribe
      } catch (error) {
        console.error("[Extensions] tool renderers subscribe failed:", error)
      }
    })()
  }
  let released = false
  return () => {
    if (released) return
    released = true
    installsHolders -= 1
    if (installsHolders === 0) {
      installsGeneration += 1
      installsUnsubscribe?.()
      installsUnsubscribe = null
    }
  }
}

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

const asked = new Map<string, Promise<ToolRenderResult>>()
const settled = new Map<string, ToolRenderResult>()

function answerKey(
  conversationId: number,
  toolCallId: string,
  phase: ToolRenderPhase,
  renderer: MatchedRenderer,
  tick: string
): string {
  return [
    conversationId,
    toolCallId,
    phase,
    renderer.instance,
    renderer.activation,
    renderer.renderer,
    tick,
  ].join("\u0000")
}

function remember(key: string, answer: Promise<ToolRenderResult>): void {
  asked.set(key, answer)
  while (asked.size > MAX_CACHED_ANSWERS) {
    const oldest = asked.keys().next().value
    if (oldest === undefined) break
    asked.delete(oldest)
    settled.delete(oldest)
  }
}

/** Drops a running call's answers once it completed. */
function forgetRunning(conversationId: number, toolCallId: string): void {
  const prefix = `${conversationId}\u0000${toolCallId}\u0000running\u0000`
  for (const key of [...asked.keys()]) {
    if (key.startsWith(prefix)) {
      asked.delete(key)
      settled.delete(key)
    }
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** The answer as a `ToolRenderResult`, or `null` when it is none (the
 *  backend checks it; this keeps a malformed one from reaching a row). */
function asToolRenderResult(value: unknown): ToolRenderResult | null {
  if (!isRecord(value)) return null
  switch (value.kind) {
    case "keep":
      return { kind: "keep" }
    case "omit":
      return { kind: "omit" }
    case "replace":
      return isRecord(value.spec) &&
        typeof value.spec.root === "string" &&
        isRecord(value.spec.elements)
        ? { kind: "replace", spec: value.spec as unknown as PanelSpec }
        : null
    default:
      return null
  }
}

const KEEP: ToolRenderResult = { kind: "keep" }

function cutUtf8(text: string, max: number): { text: string; cut: boolean } {
  const bytes = new TextEncoder().encode(text)
  if (bytes.length <= max) return { text, cut: false }
  let end = max
  // Back to the first byte of the character that would be split.
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end -= 1
  return { text: new TextDecoder().decode(bytes.subarray(0, end)), cut: true }
}

/** `rawInput` as the events carry it (`event_raw_input`): the parsed JSON
 *  when its text fits in 16 KB, else the first 16 KB of the text. */
function renderRawInput(raw: unknown): { value?: unknown; cut: boolean } {
  if (raw === undefined || raw === null) return { cut: false }
  const text = typeof raw === "string" ? raw : JSON.stringify(raw)
  if (typeof text !== "string") return { cut: false }
  const cut = cutUtf8(text, MAX_TOOL_FIELD_BYTES)
  if (cut.cut) return { value: cut.text, cut: true }
  if (typeof raw !== "string") return { value: JSON.parse(text), cut: false }
  try {
    return { value: JSON.parse(raw) as unknown, cut: false }
  } catch {
    return { value: raw, cut: false }
  }
}

/** What the renderer is sent: a copy of the call's fields, cut to size. */
function toolRenderInput(
  call: ExtensionToolCallInfo,
  phase: ToolRenderPhase
): ToolRenderInput {
  const raw = renderRawInput(call.rawInput)
  const output =
    typeof call.output === "string"
      ? cutUtf8(call.output, MAX_TOOL_FIELD_BYTES)
      : null
  const tool: ToolRenderCall = {
    kind: call.kind,
    title: call.title,
    status: call.status,
    rawInputTruncated: raw.cut,
    outputTruncated: output?.cut ?? false,
  }
  if (call.name !== null) tool.name = call.name
  if (raw.value !== undefined) tool.rawInput = raw.value
  if (output) tool.output = output.text
  return {
    conversationId: String(call.conversationId),
    toolCallId: call.toolCallId,
    phase,
    tool,
  }
}

function ask(
  key: string,
  renderer: MatchedRenderer,
  input: () => ToolRenderInput
): Promise<ToolRenderResult> {
  const cached = asked.get(key)
  if (cached) return cached
  const answer = (async (): Promise<ToolRenderResult> => {
    try {
      const outcome = await contribRequest({
        instance: renderer.instance,
        kind: "toolRender",
        id: renderer.renderer,
        input: input(),
      })
      if (outcome.kind === "error") {
        console.warn(
          `[Extensions] ${renderer.instance} could not render a tool call:`,
          outcome.error
        )
        return KEEP
      }
      const result = asToolRenderResult(outcome.value)
      if (!result) {
        console.warn(
          `[Extensions] ${renderer.instance} answered toolRender with something else:`,
          outcome.value
        )
        return KEEP
      }
      return result
    } catch (error) {
      console.warn(
        `[Extensions] ${renderer.instance} could not render a tool call:`,
        error
      )
      return KEEP
    }
  })()
  remember(key, answer)
  void answer.then((result) => {
    if (asked.get(key) === answer) settled.set(key, result)
  })
  return answer
}

/** The decided answer when every answer it needs is in, else `undefined`. */
function settledAnswer(
  renderers: readonly MatchedRenderer[],
  keys: readonly string[]
): ExtensionToolRenderAnswer | null | undefined {
  for (let index = 0; index < renderers.length; index += 1) {
    const result = settled.get(keys[index]!)
    if (result === undefined) return undefined
    if (result.kind !== "keep") {
      return { instance: renderers[index]!.instance, result }
    }
  }
  return null
}

/** Asks the renderers in order until one answers other than `keep`. */
async function decide(
  renderers: readonly MatchedRenderer[],
  keys: readonly string[],
  input: () => ToolRenderInput
): Promise<ExtensionToolRenderAnswer | null> {
  for (let index = 0; index < renderers.length; index += 1) {
    const renderer = renderers[index]!
    const result = await ask(keys[index]!, renderer, input)
    if (result.kind !== "keep") return { instance: renderer.instance, result }
  }
  return null
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

/**
 * How the extensions want this call shown, with the extension that
 * decided; `null` = as Codeg shows it (no matching renderer, every one
 * kept it, the answer is not in yet, or extensions are off).
 */
export function useExtensionToolRenderAnswer(
  call: ExtensionToolCallInfo
): ExtensionToolRenderAnswer | null {
  const extensions = useEnabledExtensions()
  const phase = toolRenderPhase(call.status)
  const { conversationId, toolCallId, name, kind } = call
  const renderers = useMemo(
    () =>
      extensions && phase && conversationId > 0 && toolCallId
        ? matchingRenderers(selectExtensionList(extensions), name, kind, phase)
        : NO_RENDERERS,
    [extensions, phase, conversationId, toolCallId, name, kind]
  )
  const currentTicks = useSyncExternalStore(subscribeTicks, getTicks, getTicks)
  const keys = useMemo(
    () =>
      phase
        ? renderers.map((renderer) =>
            answerKey(
              conversationId,
              toolCallId,
              phase,
              renderer,
              tickOf(currentTicks, renderer.instance)
            )
          )
        : [],
    [renderers, phase, conversationId, toolCallId, currentTicks]
  )
  const requestKey = keys.length > 0 ? keys.join("\u0001") : null

  // The latest fields, read when a question is sent: what the row shows
  // changing (output streaming in) asks nothing new.
  const callRef = useRef(call)
  useLayoutEffect(() => {
    callRef.current = call
  })

  const holding = renderers.length > 0
  useEffect(() => {
    if (!holding) return
    return holdInstallsSubscription()
  }, [holding])

  const [answered, setAnswered] = useState<{
    key: string
    answer: ExtensionToolRenderAnswer | null
  } | null>(null)
  useEffect(() => {
    if (requestKey === null || phase === null) return
    if (phase === "completed") forgetRunning(conversationId, toolCallId)
    if (settledAnswer(renderers, keys) !== undefined) return
    let disposed = false
    void decide(renderers, keys, () =>
      toolRenderInput(callRef.current, phase)
    ).then((answer) => {
      if (!disposed) setAnswered({ key: requestKey, answer })
    })
    return () => {
      disposed = true
    }
    // `keys` and `renderers` change with `requestKey`; a new array with the
    // same keys runs this again, which the answer cache makes free.
  }, [requestKey, phase, conversationId, toolCallId, renderers, keys])

  if (requestKey === null) return null
  const known = settledAnswer(renderers, keys)
  if (known !== undefined) return known
  return answered?.key === requestKey ? answered.answer : null
}

/** How the extensions want this call shown; `null` = as Codeg shows it. */
export function useExtensionToolRender(
  call: ExtensionToolCallInfo
): ToolRenderResult | null {
  return useExtensionToolRenderAnswer(call)?.result ?? null
}

/**
 * A tool call's row body as an extension replaced it: a line naming the
 * extension with a switch to the call as Codeg shows it
 * (`renderOriginal`), and the extension's spec drawn display-only. Falls
 * back to the original when the extension is gone meanwhile.
 */
export function ExtensionToolReplacement({
  answer,
  toolCallId,
  renderOriginal,
}: {
  answer: ExtensionToolRenderAnswer
  toolCallId: string
  renderOriginal: () => ReactNode
}) {
  const enabled = useExtensionUiEnabled()
  const extensions = useEnabledExtensions()
  const extension = extensions?.get(answer.instance) ?? null
  const name = useExtensionName()
  const t = useTranslations("extensions.B2")
  const context = useExtensionPanelContext()
  const [original, setOriginal] = useState(false)
  const spec = answer.result.kind === "replace" ? answer.result.spec : null
  const view = useMemo(
    () =>
      spec
        ? displayPanelView({
            instance: answer.instance,
            id: `toolRender-${toolCallId}`,
            title: { en: toolCallId },
            spec,
            state: null,
          })
        : null,
    [spec, answer.instance, toolCallId]
  )
  if (!enabled || !extension || !view) return <>{renderOriginal()}</>
  return (
    <div className="flex min-w-0 flex-col gap-1" data-ext-tool-render="">
      <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
        <span className="truncate">
          {t("tool.shownBy", { name: name(extension) })}
        </span>
        <Button
          type="button"
          variant="link"
          size="sm"
          className="h-auto shrink-0 p-0 text-xs"
          aria-pressed={original}
          onClick={() => setOriginal((shown) => !shown)}
        >
          {original ? t("tool.showExtension") : t("tool.showOriginal")}
        </Button>
      </div>
      {original ? (
        renderOriginal()
      ) : (
        <ExtensionPanel
          view={view}
          extension={extension}
          placement="page"
          context={context}
          className="h-auto overflow-visible p-0"
        />
      )}
    </div>
  )
}

/** Test hook: forget every answer and settings tick. */
export function resetToolRenderCache(): void {
  asked.clear()
  settled.clear()
  ticks = { all: 0, byInstance: new Map() }
}
