import { create } from "zustand"

import type { TurnId } from "@/lib/agent-contract"
import { extractAppCommandError } from "@/lib/app-error"
import type { PromptDraft } from "@/lib/types"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import type { ConversationRuntimeSession } from "@/stores/conversation-runtime-store"

// The messages that didn't reach the agent, by conversation: what the
// composer lists as "Not sent" until the user sends them again or drops them.
// Nothing here sends anything. Kept for this window only.

/** `not_sent`: it certainly never reached the agent. `unconfirmed`: nothing
 *  says it did, nor that it didn't. */
export type UnsentDelivery = "not_sent" | "unconfirmed"

export interface UnsentPrompt {
  /** The id it was sent under (`clientMessageId`). */
  opId: string
  draft: PromptDraft
  modeId: string | null
  delivery: UnsentDelivery
  /** Why, when something said so. */
  reason: string | null
}

/** A message handed to the backend, watched until the transcript holds it. */
export interface SentPrompt {
  opId: string
  draft: PromptDraft
  modeId: string | null
  /** The conversation's latest turn when it went: only a later one can be
   *  the turn it started. */
  afterTurn: TurnId | null
}

interface UnsentPromptsStore {
  unsent: Readonly<Record<number, readonly UnsentPrompt[]>>
  sent: Readonly<Record<number, readonly SentPrompt[]>>
}

export const useUnsentPromptsStore = create<UnsentPromptsStore>(() => ({
  unsent: {},
  sent: {},
}))

const NO_UNSENT: readonly UnsentPrompt[] = []
const NO_SENT: readonly SentPrompt[] = []

export function selectUnsent(
  state: UnsentPromptsStore,
  conversationId: number | null
): readonly UnsentPrompt[] {
  if (conversationId === null) return NO_UNSENT
  return state.unsent[conversationId] ?? NO_UNSENT
}

export function selectSent(
  state: UnsentPromptsStore,
  conversationId: number | null
): readonly SentPrompt[] {
  if (conversationId === null) return NO_SENT
  return state.sent[conversationId] ?? NO_SENT
}

function withList<T>(
  all: Readonly<Record<number, readonly T[]>>,
  conversationId: number,
  list: readonly T[]
): Readonly<Record<number, readonly T[]>> {
  const next = { ...all }
  if (list.length > 0) next[conversationId] = list
  else delete next[conversationId]
  return next
}

/** `prompt` is on its way to the backend. */
export function noteSentPrompt(
  conversationId: number,
  prompt: SentPrompt
): void {
  useUnsentPromptsStore.setState((state) => ({
    sent: withList(state.sent, conversationId, [
      ...selectSent(state, conversationId).filter(
        (other) => other.opId !== prompt.opId
      ),
      prompt,
    ]),
  }))
}

/** Stops watching a sent message: it arrived, or its sender settled it. */
export function settleSentPrompt(conversationId: number, opId: string): void {
  useUnsentPromptsStore.setState((state) => {
    const sent = selectSent(state, conversationId)
    const left = sent.filter((prompt) => prompt.opId !== opId)
    if (left.length === sent.length) return state
    return { sent: withList(state.sent, conversationId, left) }
  })
}

/** Lists `prompt` as not sent, and stops watching it. */
export function addUnsentPrompt(
  conversationId: number,
  prompt: UnsentPrompt
): void {
  settleSentPrompt(conversationId, prompt.opId)
  useUnsentPromptsStore.setState((state) => ({
    unsent: withList(state.unsent, conversationId, [
      ...selectUnsent(state, conversationId).filter(
        (other) => other.opId !== prompt.opId
      ),
      prompt,
    ]),
  }))
}

/** Takes a message off the list: dropped, sent again, or it arrived. */
export function removeUnsentPrompt(conversationId: number, opId: string): void {
  useUnsentPromptsStore.setState((state) => {
    const unsent = selectUnsent(state, conversationId)
    const left = unsent.filter((prompt) => prompt.opId !== opId)
    if (left.length === unsent.length) return state
    return { unsent: withList(state.unsent, conversationId, left) }
  })
}

/** Conversation ids are one backend's. */
export function resetUnsentPrompts(): void {
  useUnsentPromptsStore.setState({ unsent: {}, sent: {} })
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
  // Another account is taking it over: the move answers for the message.
  if (transcript.session.relay?.state === "moving") return "waiting"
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
