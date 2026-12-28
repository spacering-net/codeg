import { create } from "zustand"

import type { QueuedMessage } from "@/hooks/use-message-queue"
import type { TurnId } from "@/lib/agent-contract"
import { extractAppCommandError } from "@/lib/app-error"
import type { AgentType, PromptDraft } from "@/lib/types"
import {
  forgetWaitingPrompts,
  saveWaitingPrompts,
  takeLeftPrompts,
  type PromptOwner,
  type UnsentDelivery,
  type UnsentPrompt,
} from "@/lib/waiting-prompts"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import type { ConversationRuntimeSession } from "@/stores/conversation-runtime-store"
import { composerAgentOf } from "@/stores/conversation-source-store"

export type { UnsentDelivery, UnsentPrompt } from "@/lib/waiting-prompts"

// The messages waiting to reach the agent, by conversation (or by draft tab,
// for a chat that has none yet): the ones queued to go when it is free, and
// the ones that didn't go through, which the composer lists as "Not sent"
// until the user sends them again or drops them. Nothing here sends anything.
//
// Both are stored as they change (`waiting-prompts.ts`). What a page that is
// gone left there comes back as "Not sent", never into the queue: by now the
// message may no longer fit.

/** A message handed to the backend, watched until the transcript holds it. */
export interface SentPrompt {
  opId: string
  draft: PromptDraft
  modeId: string | null
  /** See `UnsentPrompt.agent`. */
  agent?: AgentType
  /** See `UnsentPrompt.held`. */
  held?: boolean
  /** The conversation's latest turn when it went: only a later one can be
   *  the turn it started. */
  afterTurn: TurnId | null
}

type ByOwner<V> = Readonly<Record<PromptOwner, V>>

interface UnsentPromptsStore {
  unsent: ByOwner<readonly UnsentPrompt[]>
  sent: ByOwner<readonly SentPrompt[]>
  /** The queue, live (`useMessageQueue`). */
  queued: ByOwner<QueuedMessage[]>
  /** The queued row being edited, as it was: it may go out before the edit is
   *  saved. */
  editing: ByOwner<QueuedMessage>
}

export const useUnsentPromptsStore = create<UnsentPromptsStore>(() => ({
  unsent: {},
  sent: {},
  queued: {},
  editing: {},
}))

const NO_UNSENT: readonly UnsentPrompt[] = []
const NO_SENT: readonly SentPrompt[] = []
const NO_QUEUED: QueuedMessage[] = []

export function selectUnsent(
  state: UnsentPromptsStore,
  owner: PromptOwner | null
): readonly UnsentPrompt[] {
  if (owner === null) return NO_UNSENT
  return state.unsent[owner] ?? NO_UNSENT
}

export function selectSent(
  state: UnsentPromptsStore,
  owner: PromptOwner | null
): readonly SentPrompt[] {
  if (owner === null) return NO_SENT
  return state.sent[owner] ?? NO_SENT
}

export function selectQueued(
  state: UnsentPromptsStore,
  owner: PromptOwner
): QueuedMessage[] {
  return state.queued[owner] ?? NO_QUEUED
}

/** Whether `owner` has messages waiting, queued or not sent. */
export function hasWaitingPrompts(owner: PromptOwner): boolean {
  const state = useUnsentPromptsStore.getState()
  return (
    selectQueued(state, owner).length > 0 ||
    selectUnsent(state, owner).length > 0
  )
}

function withValue<V>(
  all: ByOwner<V>,
  owner: PromptOwner,
  value: V | null
): ByOwner<V> {
  const next = { ...all }
  if (value !== null) next[owner] = value
  else delete next[owner]
  return next
}

function withList<L extends readonly unknown[]>(
  all: ByOwner<L>,
  owner: PromptOwner,
  list: L
): ByOwner<L> {
  return withValue(all, owner, list.length > 0 ? list : null)
}

/** Conversations whose last tab closed: what still comes back for them, a
 *  message the agent turned out to be busy for, joins the "Not sent" ones. */
const setAside = new Set<PromptOwner>()

/** A queued message as the "not sent" list shows it. */
function asUnsent(item: QueuedMessage): UnsentPrompt {
  return {
    opId: item.id,
    draft: item.draft,
    modeId: item.modeId,
    delivery: item.steering ? "unconfirmed" : "not_sent",
    reason: null,
    ...(item.agent ? { agent: item.agent } : {}),
    ...(item.promptHandle ? { held: true } : {}),
  }
}

/** Stores what waits for `owner`. False when it didn't all fit. */
function keep(owner: PromptOwner): boolean {
  const state = useUnsentPromptsStore.getState()
  return saveWaitingPrompts(owner, [
    ...selectUnsent(state, owner),
    ...selectQueued(state, owner).map(asUnsent),
  ])
}

/** `prompt` with the agent it is written for: the one its conversation's
 *  composer is on now, unless it says so itself. */
export function writtenNow<P extends { agent?: AgentType }>(
  owner: PromptOwner,
  prompt: P
): P {
  if (prompt.agent || typeof owner !== "number") return prompt
  const agent = composerAgentOf(owner)
  return agent === null ? prompt : { ...prompt, agent }
}

/** `prompt` is on its way to the backend. */
export function noteSentPrompt(owner: PromptOwner, prompt: SentPrompt): void {
  useUnsentPromptsStore.setState((state) => ({
    sent: withList(state.sent, owner, [
      ...selectSent(state, owner).filter((other) => other.opId !== prompt.opId),
      writtenNow(owner, prompt),
    ]),
  }))
}

/** Stops watching a sent message: it arrived, or its sender settled it. */
export function settleSentPrompt(owner: PromptOwner, opId: string): void {
  useUnsentPromptsStore.setState((state) => {
    const sent = selectSent(state, owner)
    const left = sent.filter((prompt) => prompt.opId !== opId)
    if (left.length === sent.length) return state
    return { sent: withList(state.sent, owner, left) }
  })
}

/** Lists `prompt` as not sent, and stops watching it. */
export function addUnsentPrompt(
  owner: PromptOwner,
  prompt: UnsentPrompt
): void {
  const sent = selectSent(useUnsentPromptsStore.getState(), owner).find(
    (other) => other.opId === prompt.opId
  )
  const agent = prompt.agent ?? sent?.agent
  const listed = writtenNow(owner, agent ? { ...prompt, agent } : prompt)
  settleSentPrompt(owner, prompt.opId)
  useUnsentPromptsStore.setState((state) => ({
    unsent: withList(state.unsent, owner, [
      ...selectUnsent(state, owner).filter(
        (other) => other.opId !== prompt.opId
      ),
      listed,
    ]),
  }))
  keep(owner)
}

/** Takes a message off the list: dropped, sent again, or it arrived. */
export function removeUnsentPrompt(owner: PromptOwner, opId: string): void {
  useUnsentPromptsStore.setState((state) => {
    const unsent = selectUnsent(state, owner)
    const left = unsent.filter((prompt) => prompt.opId !== opId)
    if (left.length === unsent.length) return state
    return { unsent: withList(state.unsent, owner, left) }
  })
  keep(owner)
}

export function setQueuedPrompts(
  owner: PromptOwner,
  queued: QueuedMessage[]
): void {
  useUnsentPromptsStore.setState((state) =>
    setAside.has(owner)
      ? {
          unsent: withList(state.unsent, owner, [
            ...selectUnsent(state, owner),
            ...queued.map(asUnsent),
          ]),
          queued: withList(state.queued, owner, []),
        }
      : { queued: withList(state.queued, owner, queued) }
  )
  keep(owner)
}

/** A tab shows `owner`: it has a queue (again, after `setQueueAside`). */
export function openQueue(owner: PromptOwner): void {
  setAside.delete(owner)
}

export function setEditedPrompt(
  owner: PromptOwner,
  item: QueuedMessage | null
): void {
  useUnsentPromptsStore.setState((state) => ({
    editing: withValue(state.editing, owner, item),
  }))
}

/** `owner`'s last tab closed. Its queue doesn't start again by itself when
 *  the conversation is next opened: the messages wait as "Not sent". */
export function setQueueAside(owner: PromptOwner): void {
  setAside.add(owner)
  setEditedPrompt(owner, null)
  const queued = selectQueued(useUnsentPromptsStore.getState(), owner)
  if (queued.length > 0) setQueuedPrompts(owner, queued)
}

/** The draft got its conversation: what waited there waits here now. */
export function moveWaitingPrompts(
  draft: PromptOwner,
  conversationId: number
): void {
  const state = useUnsentPromptsStore.getState()
  const unsent = selectUnsent(state, draft)
  const queued = selectQueued(state, draft)
  const edited = state.editing[draft] ?? null
  if (unsent.length === 0 && queued.length === 0 && edited === null) return
  useUnsentPromptsStore.setState({
    unsent: withList(withList(state.unsent, draft, []), conversationId, [
      ...unsent,
      ...selectUnsent(state, conversationId),
    ]),
    queued: withList(withList(state.queued, draft, []), conversationId, [
      ...queued,
      ...selectQueued(state, conversationId),
    ]),
    editing: withValue(
      withValue(state.editing, draft, null),
      conversationId,
      edited ?? state.editing[conversationId] ?? null
    ),
  })
  keep(conversationId)
  keep(draft)
}

/** Lists what pages that are gone left for `owner` (`useUnsentPrompts`, when
 *  a view of it opens). */
export function adoptLeftPrompts(owner: PromptOwner): Promise<void> {
  return takeLeftPrompts(owner, (left) => {
    useUnsentPromptsStore.setState((state) => {
      const listed = selectUnsent(state, owner)
      const added = left.filter(
        (prompt) => !listed.some((other) => other.opId === prompt.opId)
      )
      if (added.length === 0) return state
      return { unsent: withList(state.unsent, owner, [...added, ...listed]) }
    })
    return keep(owner)
  })
}

/** `owner` is gone for good — a deleted conversation, a closed draft — and
 *  takes its messages along. */
export function forgetPrompts(owner: PromptOwner): void {
  useUnsentPromptsStore.setState((state) => ({
    unsent: withList(state.unsent, owner, []),
    sent: withList(state.sent, owner, []),
    queued: withList(state.queued, owner, []),
    editing: withValue(state.editing, owner, null),
  }))
  // A draft is one page's, even where two browser tabs restored the same.
  if (typeof owner === "number") forgetWaitingPrompts(owner)
  else keep(owner)
}

/** Conversation ids are one backend's. What is stored stays: it is kept by
 *  backend. */
export function resetUnsentPrompts(): void {
  setAside.clear()
  useUnsentPromptsStore.setState({
    unsent: {},
    sent: {},
    queued: {},
    editing: {},
  })
}
registerBackendScopedStoreReset(resetUnsentPrompts)

/**
 * How a failed send call is told. A refusal, or a failure before the call
 * went out, means the message never reached the agent. A call that went out
 * and whose answer was lost on the way (the link dropped, a timeout) means
 * nobody knows.
 */
export function deliveryOfFailedSend(
  error: unknown,
  dispatched: boolean
): UnsentDelivery {
  if (!dispatched) return "not_sent"
  const appError = extractAppCommandError(error)
  if (appError?.code === "network_error") {
    // Also what an error reply without a body of its own reads as (a proxy's
    // 413): the server turned the request down.
    return /^HTTP 4\d\d$/.test(appError.message) ? "not_sent" : "unconfirmed"
  }
  // `fetch` rejects with these when it got no answer.
  if (error instanceof TypeError) return "unconfirmed"
  return error instanceof Error &&
    (error.name === "AbortError" || error.name === "TimeoutError")
    ? "unconfirmed"
    : "not_sent"
}

/**
 * What the transcript says of a sent message. The backend reports a prompt
 * the agent refused, or lost, only as a turn that failed without the message
 * in it, and one stopped before the agent took it as a cancelled turn without
 * it:
 *  - `settled`: no longer pending here — it arrived, or was rolled back;
 *  - `waiting`: nothing to say yet;
 *  - anything else: that turn ended without it, and its failure if it had one.
 */
export function sentPromptVerdict(
  session: ConversationRuntimeSession | undefined,
  sent: Pick<SentPrompt, "opId" | "afterTurn">
): "waiting" | "settled" | { reason: string | null } {
  if (!session) return "waiting"
  if (!session.optimisticTurns.some((turn) => turn.id === sent.opId)) {
    return "settled"
  }
  const transcript = session.transcript
  const turn = transcript?.turns[transcript.turns.length - 1]
  if (!transcript || !turn || turn.turn_id === sent.afterTurn) return "waiting"
  if (
    turn.origin === "agent" ||
    !turn.stop_reason ||
    (!turn.failure && turn.stop_reason !== "cancelled")
  ) {
    return "waiting"
  }
  const holdsMessage = transcript.items.some(
    (item) => item.type === "user_message" && item.turn_id === turn.turn_id
  )
  return holdsMessage ? "waiting" : { reason: turn.failure?.message ?? null }
}

/** Whether the transcript holds the message sent under `opId`. */
export function transcriptHoldsPrompt(
  session: ConversationRuntimeSession | undefined,
  opId: string
): boolean {
  return (session?.transcript?.items ?? []).some(
    (item) => item.type === "user_message" && item.op_id === opId
  )
}

/** The conversation's latest turn as the runtime session shows it. */
export function latestTurnOf(
  session: ConversationRuntimeSession | undefined
): TurnId | null {
  const turns = session?.transcript?.turns
  return turns?.[turns.length - 1]?.turn_id ?? null
}
