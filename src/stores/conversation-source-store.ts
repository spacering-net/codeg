"use client"

/**
 * Which source the conversations on screen run on, what is picked for their
 * next message, and why one can't go on where it is: read once per
 * conversation however many surfaces show it, and again whenever the backend
 * says it changed, wherever that was done.
 */

import { useEffect } from "react"
import { create } from "zustand"

import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type AgentSwitchOptions,
  type Carried,
  type ConversationSettings,
  type ConversationSource,
  type MoveMethod,
  type SettledMessage,
  type SwitchStart,
} from "@/lib/agent-contract"
import { defaultsForPick } from "@/lib/agent-pick-settings"
import {
  getAgentSwitchOptions,
  getConversationSource,
  setConversationStays,
  settleAgentSwitch,
  switchSource,
  type SwitchSourceInput,
} from "@/lib/api/conversation-source"
import {
  CONVERSATION_SOURCE_CHANGED_EVENT,
  SOURCES_CHANGED_EVENT,
  type SourcesChangedPayload,
} from "@/lib/api/sources"
import { getKnownAgentOptions } from "@/lib/known-agent-options"
import { rememberConversationSettings } from "@/lib/known-conversation-settings"
import { MODEL_CONFIG_OPTION_ID } from "@/lib/model-config-groups"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import { parseSourceError } from "@/lib/source-error"
import type { UnsubscribeFn } from "@/lib/transport/types"
import type { AgentType } from "@/lib/types"

import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"
import type { ComingSwitch } from "./conversation-runtime/shape"
import { settleSourceRefusal } from "./source-refusals-store"

/** Another agent asked for, for the conversation's next message. */
export interface AgentWish {
  /** `null`: such a pick is taken back. */
  agent: AgentType | null
  /** Which of its sources; absent: the one it would go on with. */
  instance?: AgentInstanceId
  /** Only what the user set for it, here or for all new conversations of the
   *  agent: the backend knows the rest. */
  model?: string
  start?: SwitchStart
  /** The work in the background that may end for it, by name: the user agreed
   *  to that for this pick, whatever they set for it. */
  mayEnd?: readonly string[]
}

interface ConversationSourceStore {
  /** By conversation id; absent until read. */
  sources: Readonly<Record<number, ConversationSource>>
  /** Asked for and not answered yet: shown as if it were so. */
  wishes: Readonly<Record<number, AgentWish>>
  /** The other agents a conversation can go on with; absent until read,
   *  `null` where the backend can't say. */
  agentOptions: Readonly<Record<number, AgentSwitchOptions | null>>
}

export const useConversationSourceStore = create<ConversationSourceStore>(
  () => ({ sources: {}, wishes: {}, agentOptions: {} })
)

function without<T>(
  record: Readonly<Record<number, T>>,
  id: number
): Readonly<Record<number, T>> {
  if (!(id in record)) return record
  const rest = { ...record }
  delete rest[id]
  return rest
}

// Requests are numbered as they are sent, and an answer never replaces a newer
// one of the same conversation.
let issued = 0
/** Answers to requests before this one are another backend's. */
let first = 0
const applied = new Map<number, number>()

function apply(request: number, source: ConversationSource): void {
  const id = source.conversation_id
  if (request < Math.max(first, applied.get(id) ?? 0)) return
  applied.set(id, request)
  const stood = useConversationSourceStore.getState().sources[id]?.next
  const to = source.next?.instance
  const picking = pickings.get(id)
  if (picking && stood?.instance !== to && picking.consent?.to !== to) {
    // Used, taken back or replaced, here or elsewhere.
    picking.consent = undefined
  }
  const before = agentOn(id)
  useConversationSourceStore.setState((state) => ({
    sources: { ...state.sources, [id]: source },
  }))
  const agent = agentOn(id)
  if (source.settings && agent) {
    rememberConversationSettings(id, agent, source.settings)
  }
  // The ones read are those beside the agent it was on.
  const { agentOptions } = useConversationSourceStore.getState()
  if (agentOptions[id] && before !== null && before !== agent) {
    void readAgentOptions(id)
  }
}

/** The agent the conversation runs on, once read. */
function agentOn(id: number): AgentType | null {
  const { sources } = useConversationSourceStore.getState()
  const source = sources[id]
  return (source && parseAgentInstanceId(source.instance)?.kind) || null
}

/** Reads it again. A failure keeps what there is. */
export async function refreshConversationSource(
  conversationId: number
): Promise<void> {
  issued += 1
  const request = issued
  try {
    apply(request, await getConversationSource(conversationId))
  } catch (error) {
    // The row still names its source, and the next change reads again.
    console.warn("[ConversationSource] read:", error)
  }
}

/** The conversation was found to run on `agent`. Where another one was read,
 *  the news of the change never got here, and it is read again. */
export function noteAgentFound(conversationId: number, agent: AgentType): void {
  const read = agentOn(conversationId)
  if (read !== null && read !== agent) {
    void refreshConversationSource(conversationId)
  }
}

/** The conversations shown, and by how many surfaces. */
const shown = new Map<number, number>()
let disposers: Array<() => void> = []

function listen<T>(event: string, handler: (payload: T) => void): void {
  let unsubscribe: UnsubscribeFn | null = null
  let disposed = false
  try {
    void subscribe<T>(event, handler).then(
      (dispose) => {
        if (disposed) dispose()
        else unsubscribe = dispose
      },
      () => {}
    )
  } catch {
    // No transport to subscribe through: mounts still read.
  }
  disposers.push(() => {
    disposed = true
    unsubscribe?.()
  })
}

function startListening(): void {
  listen<{ conversation_id: number }>(
    CONVERSATION_SOURCE_CHANGED_EVENT,
    ({ conversation_id }) => {
      if (shown.has(conversation_id)) {
        void refreshConversationSource(conversation_id)
      }
    }
  )
  // One turned off, removed or back again: whether a conversation can go on
  // where it is depends on it.
  listen<SourcesChangedPayload>(SOURCES_CHANGED_EVENT, ({ kind }) => {
    const { sources } = useConversationSourceStore.getState()
    for (const id of shown.keys()) {
      const held = sources[id]
      const of = held && parseAgentInstanceId(held.instance)?.kind
      if (!of || of === kind) void refreshConversationSource(id)
    }
  })
  try {
    const offReconnect = onTransportReconnect(() => {
      for (const id of shown.keys()) void refreshConversationSource(id)
    })
    if (offReconnect) disposers.push(offReconnect)
  } catch {
    // No transport yet: nothing to reconnect.
  }
}

function stopListening(): void {
  const running = disposers
  disposers = []
  for (const dispose of running) dispose()
}

function show(conversationId: number): () => void {
  if (shown.size === 0) startListening()
  const by = shown.get(conversationId) ?? 0
  shown.set(conversationId, by + 1)
  // Never a store write inside the effect that mounts the first reader.
  if (by === 0) {
    queueMicrotask(() => void refreshConversationSource(conversationId))
  }
  return () => {
    const left = (shown.get(conversationId) ?? 1) - 1
    if (left > 0) {
      shown.set(conversationId, left)
      return
    }
    // Already out: a test's reset took it.
    if (shown.delete(conversationId) && shown.size === 0) stopListening()
  }
}

/** What the conversation runs on, kept current while mounted; `null` for a
 *  draft, and until it is read. */
export function useConversationSource(
  conversationId: number | null
): ConversationSource | null {
  useEffect(
    () => (conversationId === null ? undefined : show(conversationId)),
    [conversationId]
  )
  return useConversationSourceStore((state) =>
    conversationId === null ? null : (state.sources[conversationId] ?? null)
  )
}

/** Goes on with another source, at once or with the next message; rejects
 *  when it couldn't, and the conversation is where it was. */
export async function switchConversationSource(
  input: SwitchSourceInput
): Promise<ConversationSource> {
  issued += 1
  const request = issued
  const source = await switchSource(input)
  apply(request, source)
  settleSourceRefusal(input.conversationId)
  return source
}

// ── Another agent for the next message ──

/** How a pick ended. */
export type AgentPicked =
  /** The next message goes there; or none was left to take back. */
  | { type: "picked" }
  /** Something else was picked before this one was through: that counts. */
  | { type: "replaced" }
  /** Work still runs in the background, which the change would end: `tasks`
   *  by name. The conversation is where it was; picked again with
   *  `stopBackgroundWork` it goes. */
  | { type: "busy"; tasks: string[] }
  /** The agent has nothing it could run on now. */
  | { type: "not_ready" }
  /** The conversation is where it was. */
  | { type: "failed"; error: unknown }

interface Asked extends AgentWish {
  /** The user has just agreed that the background work ends. */
  stopBackgroundWork?: boolean
}

/** One conversation's picks. They are sent one after the other; of the ones
 *  made meanwhile only the last. */
interface Picking {
  /** How the last one made ends; `null` while none is asked for. */
  last: Promise<AgentPicked> | null
  /** The one to send next. */
  after: { asked: Asked; tell: (how: AgentPicked) => void } | null
  /** The background work the user was last asked about. */
  named?: readonly string[]
  /** `AgentWish.mayEnd` of the pick of `to`, for as long as that isn't known
   *  to be gone. */
  consent?: { to: AgentInstanceId; tasks: readonly string[] }
}

const pickings = new Map<number, Picking>()

function pickingOf(id: number): Picking {
  const picking = pickings.get(id) ?? { last: null, after: null }
  pickings.set(id, picking)
  return picking
}

const reading = new Map<number, Promise<void>>()

/** Reads the agents the conversation can go on with, once however many
 *  surfaces ask. A failure keeps what there is. */
export function readAgentOptions(conversationId: number): Promise<void> {
  const running = reading.get(conversationId)
  if (running) return running
  const read: Promise<void> = readAgents(conversationId).finally(() => {
    if (reading.get(conversationId) === read) reading.delete(conversationId)
  })
  reading.set(conversationId, read)
  return read
}

async function readAgents(conversationId: number): Promise<void> {
  const era = first
  const before = agentOn(conversationId)
  let options: AgentSwitchOptions | null
  try {
    options = await getAgentSwitchOptions(conversationId)
  } catch (error) {
    // As a backend does that doesn't switch agents yet.
    console.warn("[ConversationSource] agents:", error)
    options = null
  }
  if (era !== first) return
  // It went elsewhere meanwhile: these are the ones beside the agent before.
  if (before !== null && before !== agentOn(conversationId)) {
    return readAgents(conversationId)
  }
  useConversationSourceStore.setState((state) => {
    const held = state.agentOptions[conversationId]
    if (options === null && held !== undefined) return state
    return {
      agentOptions: { ...state.agentOptions, [conversationId]: options },
    }
  })
}

async function instanceFor(
  conversationId: number,
  { agent, instance }: Asked
): Promise<AgentInstanceId | null> {
  if (agent === null) {
    const { sources } = useConversationSourceStore.getState()
    const read =
      sources[conversationId] ?? (await getConversationSource(conversationId))
    return read.instance
  }
  if (instance !== undefined) return instance
  const listed = () => {
    const { agentOptions } = useConversationSourceStore.getState()
    const agents = agentOptions[conversationId]?.agents ?? []
    return agents.find((option) => option.agent === agent)?.instance ?? null
  }
  const known = listed()
  if (known !== null) return known
  await readAgentOptions(conversationId)
  return listed()
}

/** What the user set for the pick, and their own defaults for an agent the
 *  conversation has no settings of. */
function withDefaults(
  id: number,
  { agent, model, start }: Asked,
  to: AgentInstanceId
): Pick<Asked, "model" | "start"> {
  const { agentOptions } = useConversationSourceStore.getState()
  const option = agentOptions[id]?.agents?.find((one) => one.agent === agent)
  if (!option) return { model, start }
  const known = getKnownAgentOptions(option.agent, to)
  const { [MODEL_CONFIG_OPTION_ID]: usual, ...options } = defaultsForPick(
    option,
    known
  )
  return {
    model: model ?? usual,
    start:
      Object.keys(options).length > 0
        ? { ...start, options: { ...options, ...start?.options } }
        : start,
  }
}

/** Asks the backend for one pick. Never rejects. */
async function ask(
  id: number,
  picking: Picking,
  asked: Asked
): Promise<AgentPicked> {
  const { mayEnd, stopBackgroundWork: agreedNow } = asked
  try {
    const to = await instanceFor(id, asked)
    if (to === null) return { type: "not_ready" }
    const { model, start } = withDefaults(id, asked, to)
    // Before it is sent: news that comes in meanwhile may end it already, and
    // the answer doesn't bring it back.
    if (agreedNow && mayEnd) picking.consent = { to, tasks: mayEnd }
    const send = async (stopBackgroundWork: boolean): Promise<AgentPicked> => {
      await switchConversationSource({
        conversationId: id,
        to,
        model,
        start,
        when: "next_message",
        stopBackgroundWork,
      })
      const { sources } = useConversationSourceStore.getState()
      if (!mayEnd || sources[id]?.next?.instance !== to) {
        picking.consent = undefined
      }
      return { type: "picked" }
    }
    if (agreedNow) return await send(true)
    try {
      return await send(false)
    } catch (error) {
      const told = parseSourceError(error)
      if (told?.code !== "source_busy") throw error
      const { tasks } = told
      // Taken back elsewhere, say, while this was asked.
      if (mayEnd && picking.consent?.tasks !== mayEnd) {
        return { type: "replaced" }
      }
      if (mayEnd && tasks.every((task) => mayEnd.includes(task))) {
        return await send(true)
      }
      picking.named = tasks
      return { type: "busy", tasks }
    }
  } catch (error) {
    if (agreedNow) picking.consent = undefined
    return { type: "failed", error }
  }
}

function wish(id: number, asked: Asked): void {
  const { agent, instance, model, start, mayEnd } = asked
  useConversationSourceStore.setState((state) => ({
    wishes: {
      ...state.wishes,
      [id]: { agent, instance, model, start, mayEnd },
    },
  }))
}

async function askInTurn(
  id: number,
  picking: Picking,
  made: NonNullable<Picking["after"]>
): Promise<void> {
  let now: Picking["after"] = made
  while (now !== null) {
    const how = await ask(id, picking, now.asked)
    const next: Picking["after"] = picking.after
    picking.after = null
    if (pickings.get(id) !== picking) {
      // Another backend's by now.
      next?.tell({ type: "replaced" })
      now.tell({ type: "replaced" })
      return
    }
    if (next === null) {
      picking.last = null
      useConversationSourceStore.setState((state) => ({
        wishes: without(state.wishes, id),
      }))
    }
    now.tell(next === null ? how : { type: "replaced" })
    now = next
  }
}

function askFor(id: number, asked: Asked): Promise<AgentPicked> {
  wish(id, asked)
  const picking = pickingOf(id)
  const told = new Promise<AgentPicked>((tell) => {
    if (picking.last === null) {
      void askInTurn(id, picking, { asked, tell })
    } else {
      picking.after?.tell({ type: "replaced" })
      picking.after = { asked, tell }
    }
  })
  picking.last = told
  return told
}

/** The pick of another agent that stands, or is being made. */
export function standingPick(id: number): AgentWish | null {
  const { sources, wishes } = useConversationSourceStore.getState()
  const wished = wishes[id]
  if (wished) return wished.agent === null ? null : wished
  const next = sources[id]?.next
  const agent = next && parseAgentInstanceId(next.instance)?.kind
  if (!next || !agent) return null
  const { instance, model, start } = next
  const mayEnd = pickings.get(id)?.consent?.tasks
  return { agent, instance, model, start, mayEnd }
}

export interface PickAgentInput {
  agent: AgentType
  /** One of its sources picked by hand; absent: the one it would go on
   *  with. */
  instance?: AgentInstanceId
  /** The user agreed that the background work ends. */
  stopBackgroundWork?: boolean
}

/**
 * Has the next message go to another agent. Shown at once, on every surface;
 * the last pick counts. One of the same agent keeps what was set for it, but
 * for the model, which another source may not have.
 */
export function pickAgent(
  conversationId: number,
  { agent, instance, stopBackgroundWork }: PickAgentInput
): Promise<AgentPicked> {
  const standing = standingPick(conversationId)
  const kept = standing?.agent === agent ? standing : null
  const to = instance ?? kept?.instance
  return askFor(conversationId, {
    agent,
    instance: to,
    start: kept?.start,
    model: to === kept?.instance ? kept?.model : undefined,
    stopBackgroundWork,
    // Said for this pick alone, not for the one that stood.
    mayEnd: stopBackgroundWork
      ? pickings.get(conversationId)?.named
      : undefined,
  })
}

/** What the user set for the agent picked, one or several at a time. */
export interface AgentPickChange {
  mode?: string
  model?: string
  /** By option id. */
  options?: Readonly<Record<string, string>>
  /** See `SwitchStart.unlisted_ok`. */
  unlistedOk?: boolean
}

/** Changes what the picked agent starts with. `replaced` when none is
 *  picked any more. */
export function changeAgentPick(
  conversationId: number,
  { mode, model, options, unlistedOk }: AgentPickChange
): Promise<AgentPicked> {
  const standing = standingPick(conversationId)
  if (!standing) return Promise.resolve({ type: "replaced" })
  const start: SwitchStart = { ...standing.start }
  if (mode !== undefined) start.mode = mode
  if (options) start.options = { ...start.options, ...options }
  if (unlistedOk !== undefined) start.unlisted_ok = unlistedOk
  return askFor(conversationId, {
    ...standing,
    start,
    model: model ?? standing.model,
  })
}

/**
 * What the agent picked offers on `to` became known: the user's own defaults
 * for it go along now, as they do with a pick made later. Not where they have
 * set anything for it by then.
 */
export async function addDefaultsToPick(
  conversationId: number,
  to: AgentInstanceId
): Promise<void> {
  const { agentOptions } = useConversationSourceStore.getState()
  if (agentOptions[conversationId] === undefined) {
    await readAgentOptions(conversationId)
  }
  // Whoever made a pick is told first how it ended.
  while (pickings.get(conversationId)?.last) {
    await pickings.get(conversationId)?.last
  }
  const standing = standingPick(conversationId)
  if (standing?.instance !== to || standing.model) return
  if (Object.keys(standing.start?.options ?? {}).length > 0) return
  const { model, start } = withDefaults(conversationId, standing, to)
  if (model === standing.model && start === standing.start) return
  await askFor(conversationId, { ...standing, model, start })
}

/** Whose settings and commands the conversation's composer shows: the agent its
 *  next message goes to. `null` until it is read. */
export function composerAgentOf(conversationId: number): AgentType | null {
  return standingPick(conversationId)?.agent ?? agentOn(conversationId)
}

/** The agent picked, when that is another one than the conversation is on. */
function otherAgentPicked(id: number): AgentType | null {
  const agent = standingPick(id)?.agent ?? null
  return agent === agentOn(id) ? null : agent
}

/** How the conversation goes on with another agent. `native`: nothing was said
 *  yet, and nothing marks the change. */
const METHOD_OF = {
  native: null,
  recent: "fresh_with_handoff",
  since_then: "resume_with_handoff",
} as const satisfies Record<Carried, MoveMethod | null>

/** The switch to another agent the next message makes, to be shown as soon as
 *  that is sent; `undefined`: there is none to show, or where it goes isn't
 *  known. */
export function switchOfNextMessage(
  conversationId: number
): ComingSwitch | undefined {
  const { sources, agentOptions } = useConversationSourceStore.getState()
  const from = sources[conversationId]?.instance
  const agent = otherAgentPicked(conversationId)
  if (from === undefined || agent === null) return undefined
  const pick = standingPick(conversationId)
  const option = agentOptions[conversationId]?.agents?.find(
    (one) => one.agent === agent
  )
  const to = pick?.instance ?? option?.instance
  if (to === undefined || option?.carried === "native") return undefined
  // What goes along to one source needn't to another.
  const carried = to === option?.instance ? option.carried : undefined
  return {
    from,
    to,
    method: carried ? METHOD_OF[carried] : null,
    model: pick?.model ?? option?.model ?? null,
  }
}

/**
 * The agent the next message takes the conversation to, when that is another
 * one than it is on, else `null`. While a pick is being made that is said once
 * it is through, so that a message sent right after it goes where the composer
 * said; it rejects as the backend does (`parseSourceError`) when the pick
 * didn't take, or was taken back or replaced by another agent's meanwhile, as
 * the message was for that agent.
 */
export function agentOfNextMessage(
  conversationId: number
): AgentType | null | Promise<AgentType | null> {
  return pickings.get(conversationId)?.last
    ? onceAsked(conversationId)
    : otherAgentPicked(conversationId)
}

async function onceAsked(id: number): Promise<AgentType | null> {
  const notSwitched = (to: AgentType | null | undefined) => ({
    code: "source_not_switched",
    message: "",
    params: { to },
  })
  const writtenFor = composerAgentOf(id)
  for (;;) {
    const last = pickings.get(id)?.last
    if (!last) {
      if (writtenFor !== null && composerAgentOf(id) !== writtenFor) {
        throw notSwitched(writtenFor)
      }
      return otherAgentPicked(id)
    }
    const to = standingPick(id)?.agent
    const how = await last
    if (how.type === "failed") throw how.error
    if (how.type === "busy") {
      const { tasks } = how
      throw { code: "source_busy", message: "", params: { tasks } }
    }
    if (how.type === "not_ready") throw notSwitched(to)
  }
}

/** Stays with the agent it is on after all. */
export function takeAgentPickBack(
  conversationId: number
): Promise<AgentPicked> {
  return askFor(conversationId, { agent: null })
}

/** The user's word on a message nobody knows the fate of; see
 *  `ConversationSource.unsettled`. Answers with the message when this took it
 *  back. Rejects when it couldn't be kept. */
export async function settleConversationAgent(
  conversationId: number,
  goesOn: boolean
): Promise<SettledMessage | null> {
  issued += 1
  const request = issued
  const { source, message } = await settleAgentSwitch(conversationId, goesOn)
  apply(request, source)
  return message ?? null
}

/** "Don't switch this conversation automatically": shown at once, and taken
 *  back when it couldn't be stored. */
export async function changeConversationStays(
  conversationId: number,
  stays: boolean
): Promise<void> {
  const put = (value: boolean) =>
    useConversationSourceStore.setState((state) => {
      const held = state.sources[conversationId]
      if (!held) return state
      return {
        sources: {
          ...state.sources,
          [conversationId]: { ...held, stays: value },
        },
      }
    })
  put(stays)
  try {
    await setConversationStays(conversationId, stays)
  } catch (error) {
    put(!stays)
    throw error
  }
}

function sameSettings(
  a: ConversationSettings | undefined,
  b: ConversationSettings
): boolean {
  if (!a || a.mode !== b.mode || a.next_mode !== b.next_mode) return false
  const [was, is] = [a.options ?? {}, b.options ?? {}]
  const ids = Object.keys(is)
  return (
    ids.length === Object.keys(was).length &&
    ids.every((id) => was[id] === is[id])
  )
}

/** What its session with `agent` is set to now, as the backend records on its
 *  row too: so that the conversation is shown on it again when it is next
 *  opened. */
export function noteConversationSettings(
  conversationId: number,
  agent: AgentType,
  settings: ConversationSettings
): void {
  rememberConversationSettings(conversationId, agent, settings)
  // Its row may still name the agent it has just come from.
  if (agentOn(conversationId) !== agent) return
  useConversationSourceStore.setState((state) => {
    const held = state.sources[conversationId]
    if (!held || sameSettings(held.settings, settings)) return state
    return {
      sources: { ...state.sources, [conversationId]: { ...held, settings } },
    }
  })
}

function reset(): void {
  issued += 1
  first = issued
  applied.clear()
  reading.clear()
  pickings.clear()
  useConversationSourceStore.setState({
    sources: {},
    wishes: {},
    agentOptions: {},
  })
}

registerBackendScopedStoreReset(reset)

/** Test-only: a cold store and no listeners. */
export function resetConversationSourcesForTest(): void {
  stopListening()
  shown.clear()
  reset()
}
