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
 * Asking: every matching renderer of every enabled extension, in the
 * extensions' order (`selectExtensionList`) and each extension's
 * declaration order, one at a time; the first answer that is not `keep`
 * decides and the rest are not asked. An error, a malformed answer or no
 * answer at all counts as `keep` (logged, never a toast). No matching
 * renderer: no request at all. A question is sent with the call as it was
 * when it was decided to ask (one snapshot for every renderer of it), and
 * a question the row no longer needs (it moved on, it went away,
 * extensions were switched off) asks no further renderer.
 *
 * Caching: one answer per (conversation, tool call, phase, instance,
 * activation, renderer, settings tick), module-wide, so re-rendering a row
 * (or the same call in another view) asks nothing again; a row showing a
 * call re-renders when one of its own answers comes in (rows listen by
 * answer key, not to every answer). The running phase is
 * asked once, when the row first shows running; its answer is dropped once
 * the call completes (a new phase, a new question). A new activation of
 * the extension (reload, update) is a new key.
 *
 * Settings: `extensions://installs-changed` also reports runtime changes
 * (a process started, stopped idle), so it is only a cue: on it (and on a
 * reconnect) the settings of the extensions the rows on screen use are
 * read again (`extensions_settings_get`), and only an extension whose
 * settings (their target generation, values, set secret keys and revision,
 * which secret writes move too) differ from the last read moves its tick,
 * which asks its rows again (only those: a row keys its answers on its own
 * extensions' ticks). While no row uses an extension's renderers its
 * settings are not watched, but its answers are kept (up to the cache's
 * cap): the next row using it reads its settings again and asks again only
 * if they differ from the last read, so a folded reply, a turn scrolled
 * back into view or a conversation switched back to shows its calls as
 * they were.
 */

import {
  useCallback,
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
  displayPlacement,
  mountsOf,
  useExtensionSurfaceVisible,
} from "@/components/extensions/mounts/timeline-items"
import { useExtensionPanelContext } from "@/components/extensions/panel-context"
import {
  useEnabledExtensions,
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import { Button } from "@/components/ui/button"
import type { StepStatus, ToolStepKind } from "@/lib/activity/types"
import {
  contribRequest,
  getExtensionSettings,
  onInstallsChanged,
} from "@/lib/extensions/api"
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
import { onTransportReconnect } from "@/lib/platform"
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
  sleep: "other",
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
  "start-agent": "other",
  "tell-agent": "other",
  "list-agents": "other",
  "stop-agent": "other",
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

/** Every renderer that takes the call: the extensions in their order,
 *  each extension's renderers in its declaration order. */
function matchingRenderers(
  extensions: readonly ExtensionContributions[],
  name: string | null,
  kind: string,
  phase: ToolRenderPhase
): readonly MatchedRenderer[] {
  const matched: MatchedRenderer[] = []
  for (const extension of extensions) {
    for (const renderer of mountsOf(extension)?.toolRenderers ?? []) {
      const inPhase =
        renderer.phases === undefined ||
        renderer.phases.length === 0 ||
        renderer.phases.includes(phase)
      const takes =
        (renderer.tools ?? []).some((tool) => toolNameMatches(tool, name)) ||
        (renderer.kinds ?? []).includes(kind)
      if (inPhase && takes) {
        matched.push({
          instance: extension.instance,
          activation: extension.activation,
          renderer: renderer.id,
        })
      }
    }
  }
  return matched.length > 0 ? matched : NO_RENDERERS
}

/** What {@link useHasExtensionToolRenderer} reads of a call. */
export interface ExtensionToolCallShape {
  name: string | null
  kind: string
}

/**
 * Whether an enabled extension has a renderer that could take a call, in
 * either phase, or `null` when no enabled extension declares a renderer
 * (or extensions are off). A list of activity rows draws a group of calls
 * as one row; a group with such a call is drawn as its calls' own rows, so
 * each can be asked. Decided by the declarations alone (not by an answer,
 * not by the phase), so the grouping does not change as answers come in or
 * the calls finish. Stable while the contributions are.
 */
export function useExtensionToolRendererTakes():
  | ((call: ExtensionToolCallShape) => boolean)
  | null {
  const extensions = useEnabledExtensions()
  return useMemo(() => {
    if (!extensions) return null
    const list = selectExtensionList(extensions).filter(
      (extension) => (mountsOf(extension)?.toolRenderers?.length ?? 0) > 0
    )
    if (list.length === 0) return null
    return (call: ExtensionToolCallShape) =>
      matchingRenderers(list, call.name, call.kind, "running").length > 0 ||
      matchingRenderers(list, call.name, call.kind, "completed").length > 0
  }, [extensions])
}

/** Whether {@link useExtensionToolRendererTakes} takes any of `calls`. */
export function useHasExtensionToolRenderer(
  calls: readonly ExtensionToolCallShape[]
): boolean {
  const takes = useExtensionToolRendererTakes()
  return useMemo(
    () => (takes ? calls.some((call) => takes(call)) : false),
    [takes, calls]
  )
}

// ---------------------------------------------------------------------------
// Settings ticks
// ---------------------------------------------------------------------------

let ticks: ReadonlyMap<InstanceId, number> = new Map()
const tickListeners = new Set<() => void>()

function subscribeTicks(listener: () => void): () => void {
  tickListeners.add(listener)
  return () => {
    tickListeners.delete(listener)
  }
}

function getNoTicks(): string {
  return ""
}

function subscribeNothing(): () => void {
  return () => {}
}

/** The ticks of `instancesKey`'s instances (one per line), in that order,
 *  as text: what a row or list keys its answers on, so a bump of another
 *  extension's tick changes nothing for it. */
function ticksOf(instancesKey: string): string {
  if (!instancesKey) return ""
  return instancesKey
    .split("\n")
    .map((instance) => ticks.get(instance) ?? 0)
    .join("\n")
}

/** Each instance's tick, from {@link ticksOf}'s text for `instancesKey`. */
function tickByInstance(
  instancesKey: string,
  ownTicks: string
): ReadonlyMap<InstanceId, string> {
  if (!instancesKey) return new Map()
  const values = ownTicks.split("\n")
  return new Map(
    instancesKey
      .split("\n")
      .map((instance, index): [InstanceId, string] => [
        instance,
        values[index] || "0",
      ])
  )
}

/** A row's or list's own ticks ({@link ticksOf}), re-rendering only when
 *  one of them moves; no instances, no subscription. */
function useOwnTicks(instancesKey: string): string {
  const getOwnTicks = useCallback(() => ticksOf(instancesKey), [instancesKey])
  const watching = instancesKey !== ""
  return useSyncExternalStore(
    watching ? subscribeTicks : subscribeNothing,
    getOwnTicks,
    getNoTicks
  )
}

function bumpTick(instance: InstanceId): void {
  const next = new Map(ticks)
  next.set(instance, (next.get(instance) ?? 0) + 1)
  ticks = next
  for (const listener of [...tickListeners]) listener()
}

/** The settings of `instance` as far as an answer depends on them; a
 *  failed read is a value of its own, so failing again is no change. */
async function readSettingsPrint(instance: InstanceId): Promise<string> {
  try {
    const view = await getExtensionSettings(instance)
    return JSON.stringify([
      view.target,
      view.values ?? null,
      [...(view.setSecretKeys ?? [])].sort(),
      // Moves on secret writes too, which change nothing else here.
      "revision" in view ? (view.revision ?? null) : null,
    ])
  } catch {
    return "!unreadable"
  }
}

/** The rows using each instance's renderers (by count), and the settings
 *  last read for it. */
const watched = new Map<InstanceId, number>()
const prints = new Map<InstanceId, string>()
const printReads = new Map<InstanceId, number>()
let watchHolders = 0
let watchGeneration = 0
let stopWatching: (() => void) | null = null

/** Reads `instance`'s settings again. `cue`: after an event, when a
 *  difference from the last read (or no last read yet) moves the tick; else
 *  the first read, which only records them. */
function refreshPrint(instance: InstanceId, cue: boolean): void {
  const read = (printReads.get(instance) ?? 0) + 1
  printReads.set(instance, read)
  const generation = watchGeneration
  void readSettingsPrint(instance).then((print) => {
    if (
      generation !== watchGeneration ||
      printReads.get(instance) !== read ||
      !watched.has(instance)
    ) {
      return
    }
    const before = prints.get(instance)
    prints.set(instance, print)
    if (cue && before !== print) bumpTick(instance)
  })
}

function onSettingsCue(instance: InstanceId | null | undefined): void {
  if (instance) {
    if (watched.has(instance)) refreshPrint(instance, true)
    return
  }
  for (const each of watched.keys()) refreshPrint(each, true)
}

/** Watches the settings of `instances` for one row; the returned function
 *  ends it. The first row subscribes, the last one unsubscribes. Answers and
 *  the settings last read outlive the rows (a folded reply, a turn scrolled
 *  out of the list, another conversation): the next row of an instance no
 *  row used meanwhile reads its settings again, and only a difference moves
 *  its tick (asks again). */
function holdSettingsWatch(instances: readonly InstanceId[]): () => void {
  watchHolders += 1
  if (watchHolders === 1) {
    const generation = ++watchGeneration
    let unlisten: (() => void) | null = null
    let disposed = false
    const offReconnect = onTransportReconnect(() => onSettingsCue(null))
    stopWatching = () => {
      disposed = true
      unlisten?.()
      offReconnect?.()
    }
    void (async () => {
      try {
        const unsubscribe = await onInstallsChanged((payload) =>
          onSettingsCue(payload.instance)
        )
        if (disposed || generation !== watchGeneration) {
          unsubscribe()
          return
        }
        unlisten = unsubscribe
      } catch (error) {
        console.error("[Extensions] tool renderers subscribe failed:", error)
      }
    })()
  }
  for (const instance of instances) {
    const rows = watched.get(instance) ?? 0
    watched.set(instance, rows + 1)
    // Unwatched until now: compared with the last read, if there was one.
    if (rows === 0) refreshPrint(instance, prints.has(instance))
  }
  let released = false
  return () => {
    if (released) return
    released = true
    for (const instance of instances) {
      const rows = (watched.get(instance) ?? 1) - 1
      if (rows > 0) {
        watched.set(instance, rows)
        continue
      }
      // Unwatched from here on: its settings may change unseen, so its
      // next row reads them again (see above). Its read count stays, so a
      // read still out is not taken for the next one.
      watched.delete(instance)
    }
    watchHolders -= 1
    if (watchHolders === 0) {
      watchGeneration += 1
      stopWatching?.()
      stopWatching = null
      watched.clear()
    }
  }
}

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

const asked = new Map<string, Promise<ToolRenderResult>>()
const settled = new Map<string, ToolRenderResult>()
/** The running phase's answer keys of each call (`<conversation>\0<call>`),
 *  so a call that completed drops them without a scan of every answer. */
const runningByCall = new Map<string, Set<string>>()
/** The rows waiting for each answer: only they re-render when it comes. */
const answerListeners = new Map<string, Set<() => void>>()

/** Listens for the answers of `keys`; the returned function stops. */
function subscribeAnswers(
  keys: readonly string[],
  listener: () => void
): () => void {
  for (const key of keys) {
    let listeners = answerListeners.get(key)
    if (!listeners) {
      listeners = new Set()
      answerListeners.set(key, listeners)
    }
    listeners.add(listener)
  }
  return () => {
    for (const key of keys) {
      const listeners = answerListeners.get(key)
      if (!listeners) continue
      listeners.delete(listener)
      if (listeners.size === 0) answerListeners.delete(key)
    }
  }
}

/** Which of `keys` have their answer in, as text: moves when one comes. */
function settledPrint(keys: readonly string[]): string {
  let print = ""
  for (const key of keys) print += settled.has(key) ? "1" : "0"
  return print
}

/** Re-renders a component as the answers of `keys` come in. */
function useAnswersOf(keys: readonly string[]): void {
  const subscribe = useCallback(
    (listener: () => void) => subscribeAnswers(keys, listener),
    [keys]
  )
  const print = useCallback(() => settledPrint(keys), [keys])
  useSyncExternalStore(subscribe, print, print)
}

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

/** The answers mounted rows use now (by count): never evicted. */
const inUse = new Map<string, number>()

function holdAnswers(keys: readonly string[]): () => void {
  for (const key of keys) inUse.set(key, (inUse.get(key) ?? 0) + 1)
  return () => {
    for (const key of keys) {
      const rows = (inUse.get(key) ?? 1) - 1
      if (rows > 0) inUse.set(key, rows)
      else inUse.delete(key)
    }
  }
}

/** The call a running phase's answer key is for (its first two fields),
 *  or `null` for a completed phase's. */
function runningCallOf(key: string): string | null {
  const first = key.indexOf("\u0000")
  const second = key.indexOf("\u0000", first + 1)
  const third = key.indexOf("\u0000", second + 1)
  if (first < 0 || second < 0 || third < 0) return null
  return key.slice(second + 1, third) === "running"
    ? key.slice(0, second)
    : null
}

/** Drops one answer. */
function forget(key: string): void {
  asked.delete(key)
  settled.delete(key)
  const call = runningCallOf(key)
  if (call === null) return
  const keys = runningByCall.get(call)
  keys?.delete(key)
  if (keys?.size === 0) runningByCall.delete(call)
}

/** Keeps `answer`; past the cap, the oldest answers no row uses go. */
function remember(key: string, answer: Promise<ToolRenderResult>): void {
  asked.set(key, answer)
  const call = runningCallOf(key)
  if (call !== null) {
    let keys = runningByCall.get(call)
    if (!keys) {
      keys = new Set()
      runningByCall.set(call, keys)
    }
    keys.add(key)
  }
  if (asked.size <= MAX_CACHED_ANSWERS) return
  // Oldest first; deleting while iterating a Map is safe.
  for (const candidate of asked.keys()) {
    if (asked.size <= MAX_CACHED_ANSWERS) break
    if (candidate === key || inUse.has(candidate)) continue
    forget(candidate)
  }
}

/** Drops a running call's answers once it completed. */
function forgetRunning(conversationId: number, toolCallId: string): void {
  const call = `${conversationId}\u0000${toolCallId}`
  const keys = runningByCall.get(call)
  if (!keys) return
  runningByCall.delete(call)
  for (const key of keys) {
    asked.delete(key)
    settled.delete(key)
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

/** At most this many `toolRender` questions are out at once per
 *  extension: a long reply's calls queue instead of flooding it, and a slow
 *  extension holds up only its own. */
const MAX_QUESTIONS_IN_FLIGHT = 2

interface QuestionGate {
  inFlight: number
  waiting: (() => void)[]
}

const questionGates = new Map<InstanceId, QuestionGate>()

/** A question's turn at `instance`; the returned function hands it on. */
async function questionTurn(instance: InstanceId): Promise<() => void> {
  let gate = questionGates.get(instance)
  if (!gate) {
    gate = { inFlight: 0, waiting: [] }
    questionGates.set(instance, gate)
  }
  const own = gate
  if (own.inFlight < MAX_QUESTIONS_IN_FLIGHT) {
    own.inFlight += 1
  } else {
    // Handed over by a finishing question, which keeps the count as it is.
    await new Promise<void>((resolve) => own.waiting.push(resolve))
  }
  let done = false
  return () => {
    if (done) return
    done = true
    const next = own.waiting.shift()
    if (next) {
      next()
      return
    }
    own.inFlight -= 1
    if (own.inFlight === 0 && questionGates.get(instance) === own) {
      questionGates.delete(instance)
    }
  }
}

/** Sends one question when its turn comes. `null`: not sent, because no
 *  mounted row or list holds `key` any more (the rows moved on while it
 *  waited: folded, another conversation, a new phase). */
async function sendQuestion(
  key: string,
  renderer: MatchedRenderer,
  input: () => ToolRenderInput
): Promise<ToolRenderResult | null> {
  const finished = await questionTurn(renderer.instance)
  try {
    if (!inUse.has(key)) return null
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
  } finally {
    finished()
  }
}

function ask(
  key: string,
  renderer: MatchedRenderer,
  input: () => ToolRenderInput
): Promise<ToolRenderResult> {
  const cached = asked.get(key)
  if (cached) return cached
  const sent = sendQuestion(key, renderer, input)
  const answer = sent.then((result) => result ?? KEEP)
  remember(key, answer)
  void sent.then((result) => {
    if (asked.get(key) !== answer) return
    // Not sent: not kept either, whoever asks later sends it afresh.
    if (result === null) {
      forget(key)
      return
    }
    settled.set(key, result)
    for (const listener of [...(answerListeners.get(key) ?? [])]) listener()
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

/** Asks the renderers in order until one answers other than `keep`, or
 *  the question is no longer wanted (`cancelled`, checked before each). */
async function decide(
  renderers: readonly MatchedRenderer[],
  keys: readonly string[],
  input: () => ToolRenderInput,
  cancelled: () => boolean
): Promise<void> {
  for (let index = 0; index < renderers.length; index += 1) {
    if (cancelled()) return
    const result = await ask(keys[index]!, renderers[index]!, input)
    if (result.kind !== "keep") return
  }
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
  const instancesKey = useMemo(
    () =>
      [...new Set(renderers.map((renderer) => renderer.instance))].join("\n"),
    [renderers]
  )
  // Only a row that asks anything follows the settings ticks, and only its
  // own extensions' ones.
  const ownTicks = useOwnTicks(instancesKey)
  const keys = useMemo(() => {
    if (!phase) return []
    const tickOf = tickByInstance(instancesKey, ownTicks)
    return renderers.map((renderer) =>
      answerKey(
        conversationId,
        toolCallId,
        phase,
        renderer,
        tickOf.get(renderer.instance) ?? "0"
      )
    )
  }, [renderers, phase, conversationId, toolCallId, instancesKey, ownTicks])
  // Re-rendered when one of its own answers comes in.
  useAnswersOf(keys)
  const requestKey = keys.length > 0 ? keys.join("\u0001") : null

  // The latest fields, read when a question is sent: what the row shows
  // changing (output streaming in) asks nothing new.
  const callRef = useRef(call)
  useLayoutEffect(() => {
    callRef.current = call
  })

  useEffect(() => {
    if (!instancesKey) return
    return holdSettingsWatch(instancesKey.split("\n"))
  }, [instancesKey])

  // The answers this row shows stay cached while it is mounted. Before the
  // question below, so they are held when it asks.
  useEffect(() => holdAnswers(keys), [keys])

  useEffect(() => {
    if (requestKey === null || phase === null) return
    if (phase === "completed") forgetRunning(conversationId, toolCallId)
    if (settledAnswer(renderers, keys) !== undefined) return
    let cancelled = false
    // One snapshot of the call for every renderer this question reaches,
    // taken now, when the row decided to ask: the row as it is in this
    // phase, whatever streams in while the renderers answer.
    const input = toolRenderInput(callRef.current, phase)
    void decide(
      renderers,
      keys,
      () => input,
      () => cancelled
    )
    return () => {
      cancelled = true
    }
    // `keys` and `renderers` change with `requestKey`; a new array with the
    // same keys runs this again, which the answer cache makes free.
  }, [requestKey, phase, conversationId, toolCallId, renderers, keys])

  if (requestKey === null) return null
  return settledAnswer(renderers, keys) ?? null
}

const NO_OMITTED: ReadonlySet<string> = new Set()

interface ListEntry {
  call: ExtensionToolCallInfo
  phase: ToolRenderPhase
  renderers: readonly MatchedRenderer[]
  keys: readonly string[]
}

/**
 * The tool calls of a list (by `toolCallId`) the extensions hide (`omit`):
 * a list of rows leaves them out before it lays its rows out, so a hidden
 * call takes no room (a windowed list would keep its height). Asks for
 * every call of the list a renderer matches, like each row does (the same
 * cached questions), and holds their answers and the settings watch while
 * the list is mounted, rows left out included. Empty while extensions are
 * off or no renderer matches; stable while the hidden calls are the same.
 */
export function useExtensionOmittedToolCalls(
  calls: readonly ExtensionToolCallInfo[]
): ReadonlySet<string> {
  const extensions = useEnabledExtensions()
  const list = useMemo(
    () =>
      extensions
        ? selectExtensionList(extensions).filter(
            (extension) => (mountsOf(extension)?.toolRenderers?.length ?? 0) > 0
          )
        : [],
    [extensions]
  )
  // Only while some extension has renderers are the settings ticks
  // followed, and only those extensions' ones.
  const listInstances = useMemo(
    () => list.map((extension) => extension.instance).join("\n"),
    [list]
  )
  const ownTicks = useOwnTicks(listInstances)
  const entries = useMemo((): readonly ListEntry[] => {
    if (list.length === 0 || calls.length === 0) return []
    const tickOf = tickByInstance(listInstances, ownTicks)
    const out: ListEntry[] = []
    for (const call of calls) {
      const phase = toolRenderPhase(call.status)
      if (!phase || call.conversationId <= 0 || !call.toolCallId) continue
      const renderers = matchingRenderers(list, call.name, call.kind, phase)
      if (renderers.length === 0) continue
      out.push({
        call,
        phase,
        renderers,
        keys: renderers.map((renderer) =>
          answerKey(
            call.conversationId,
            call.toolCallId,
            phase,
            renderer,
            tickOf.get(renderer.instance) ?? "0"
          )
        ),
      })
    }
    return out
  }, [list, calls, listInstances, ownTicks])

  // What the effects below depend on, as text: a new `calls` array with the
  // same questions (the list re-rendering as a reply streams) is no change.
  const signature = entries
    .map((entry) => entry.keys.join("\u0001"))
    .join("\u0002")
  // Re-rendered as the list's own answers come in (subscribed again only
  // when its questions change).
  const answerKeys = useMemo(
    () =>
      signature
        ? signature.split("\u0002").flatMap((entry) => entry.split("\u0001"))
        : [],
    [signature]
  )
  useAnswersOf(answerKeys)
  const instancesKey = [
    ...new Set(
      entries.flatMap((entry) =>
        entry.renderers.map((renderer) => renderer.instance)
      )
    ),
  ].join("\n")
  const entriesRef = useRef(entries)
  useLayoutEffect(() => {
    entriesRef.current = entries
  })

  useEffect(() => {
    if (!instancesKey) return
    return holdSettingsWatch(instancesKey.split("\n"))
  }, [instancesKey])

  useEffect(() => {
    if (!signature) return
    const current = entriesRef.current
    const release = holdAnswers(current.flatMap((entry) => entry.keys))
    let cancelled = false
    for (const entry of current) {
      if (entry.phase === "completed") {
        forgetRunning(entry.call.conversationId, entry.call.toolCallId)
      }
      if (settledAnswer(entry.renderers, entry.keys) !== undefined) continue
      const input = toolRenderInput(entry.call, entry.phase)
      void decide(
        entry.renderers,
        entry.keys,
        () => input,
        () => cancelled
      )
    }
    return () => {
      cancelled = true
      release()
    }
  }, [signature])

  const omittedKey = entries
    .filter(
      (entry) =>
        settledAnswer(entry.renderers, entry.keys)?.result.kind === "omit"
    )
    .map((entry) => entry.call.toolCallId)
    .join("\u0000")
  return useMemo(
    () => (omittedKey ? new Set(omittedKey.split("\u0000")) : NO_OMITTED),
    [omittedKey]
  )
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
  const visible = useExtensionSurfaceVisible()
  const [original, setOriginal] = useState(false)
  const spec = answer.result.kind === "replace" ? answer.result.spec : null
  const view = useMemo(
    () =>
      spec
        ? displayPanelView({
            instance: answer.instance,
            id: `toolRender:${toolCallId}`,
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
          placement={displayPlacement(visible)}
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
  runningByCall.clear()
  prints.clear()
  printReads.clear()
  inUse.clear()
  questionGates.clear()
  ticks = new Map()
}
