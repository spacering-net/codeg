import type { AgentRequest, ItemId } from "@/lib/agent-contract"
import { requestCardKind } from "@/lib/permission-request"

/**
 * What a conversation is parked on until the user answers: its open requests
 * (`selectOpenRequests`), sorted into the slots the cards take. One approval
 * card shows at a time (the oldest; the rest are counted on it), beside the
 * oldest question, plan approval and form or link.
 */
export interface BlockingPrompts {
  /** The conversation the requests belong to — where the cards look up the
   *  tool call an approval is about. `null` when the caller has none. */
  conversationId: number | null
  /** Every open request, oldest first. */
  requests: AgentRequest[]
  /** The oldest approval that isn't a plan, or an unknown request. */
  permission: AgentRequest | null
  /** Approvals waiting behind `permission`. */
  queued: number
  /** The oldest question set. */
  question: AgentRequest | null
  /** The oldest plan approval. */
  plan: AgentRequest | null
  /** The oldest form or link to open. */
  form: AgentRequest | null
  /** One stable id per decision asked for (`request:<request_id>`): a new
   *  decision brings a new id, an answered one takes its id away. */
  ids: string[]
}

/**
 * Which decision a conversation is parked on, collapsed to one value for a
 * surface that has room for one mark (a sidebar row, a tab). Precedence is
 * "hardest block first": a permission dialog outranks a question, which
 * outranks a plan approval — but all three mean the same thing to the user,
 * that the agent cannot move until they act. A form or a link reads as a
 * question.
 */
export type BlockingPromptKind = "permission" | "question" | "plan"

export const BLOCKING_PRIORITY: readonly BlockingPromptKind[] = [
  "permission",
  "question",
  "plan",
]

/** The one kind to show for `prompts`, or `null` when it waits on nobody. */
export function blockingPromptKind(
  prompts: BlockingPrompts | null | undefined
): BlockingPromptKind | null {
  if (!prompts) return null
  if (prompts.permission) return "permission"
  if (prompts.question || prompts.form) return "question"
  if (prompts.plan) return "plan"
  return null
}

/** The open requests as blocking prompts, or `null` when none waits. */
export function blockingPrompts(
  requests: readonly AgentRequest[] | null | undefined,
  conversationId: number | null = null
): BlockingPrompts | null {
  if (!requests || requests.length === 0) return null
  let permission: AgentRequest | null = null
  let queued = 0
  let question: AgentRequest | null = null
  let plan: AgentRequest | null = null
  let form: AgentRequest | null = null
  for (const request of requests) {
    switch (requestCardKind(request)) {
      case "approval":
      case "unknown":
        if (permission) queued += 1
        else permission = request
        break
      case "question":
        question ??= request
        break
      case "plan":
        plan ??= request
        break
      case "form":
      case "url":
        form ??= request
        break
    }
  }
  return {
    conversationId,
    requests: [...requests],
    permission,
    queued,
    question,
    plan,
    form,
    ids: requests.map((request) => `request:${request.request_id}`),
  }
}

/** The tool call the shown approval is about — the step the activity
 *  timeline marks as waiting on the user. */
export function awaitingItemId(
  prompts: BlockingPrompts | null | undefined
): ItemId | null {
  return prompts?.permission?.item_id ?? null
}
