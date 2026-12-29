// Calls for `commands::conversation_stop`: conversations stopped because what
// they ran on can't be used, and what to do about it. New calls go here, not
// in `@/lib/api`; contract types come from `@/lib/agent-contract`.
import {
  parseConversationStop,
  type ConversationStop,
  type StopAction,
  type StopAnswered,
  type StopRef,
} from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"

/** Going on starts an agent, for each of the stops that are answered. The
 *  backend carries that through whoever waits, so a call given up early would
 *  say it failed when it then goes through. */
const ANSWER_MS = 600_000

/** Why the conversation stopped and what it could go on with; `null`: it
 *  isn't stopped. */
export async function getConversationStop(
  conversationId: number
): Promise<ConversationStop | null> {
  return parseConversationStop(
    await getTransport().call<unknown>("conversation_stop_get", {
      conversationId,
    })
  )
}

/** Every stopped conversation, without what each could go on with. */
export async function listConversationStops(): Promise<ConversationStop[]> {
  const list = await getTransport().call<unknown[]>("conversation_stops_list")
  return list.flatMap((value) => parseConversationStop(value) ?? [])
}

export interface AnswerStopInput {
  conversationId: number
  attemptId: string
  action: StopAction
  /** Do so from now on without asking. */
  remember?: boolean
  /** Stopped for the same reason, and answered the same way. */
  others?: readonly StopRef[]
}

/**
 * Answers a stop. Each is answered once, by whoever is first; the asked one's
 * outcome comes first. Resolves once it went on, or began to wait for the
 * work still running.
 */
export function answerStop({
  conversationId,
  attemptId,
  action,
  remember,
  others,
}: AnswerStopInput): Promise<StopAnswered[]> {
  return getTransport().call(
    "source_stop_answer",
    {
      conversationId,
      attemptId,
      action,
      remember: remember ?? false,
      others: others ?? [],
    },
    { timeoutMs: ANSWER_MS }
  )
}
