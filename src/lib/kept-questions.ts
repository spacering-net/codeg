import type { AgentRequest } from "@/lib/agent-contract"

/** What the ids of these begin with (`pending_question_service::ID_PREFIX`). */
const ID_PREFIX = "cq-"

/**
 * Whether `request` is a question asked with Codeg's own tool,
 * `ask_user_question`. The backend keeps it until the user settles it: it
 * outlives the call, the turn and the connection it was asked on, and is
 * answered by its id with any of them or none.
 */
export function isKeptQuestion(
  request: Pick<AgentRequest, "request_id">
): boolean {
  return request.request_id.startsWith(ID_PREFIX)
}
