/**
 * Resolves a delegation binding by `parent_tool_use_id` (or, for a
 * `resume_delegation` card, by the broker task id).
 *
 * `binding` may be undefined if the parent UI mounted before the
 * `delegation_started` event was delivered (e.g. resuming an old conversation
 * from disk where the live broker has long since cleared the binding); callers
 * then fall back to what the tool call itself says.
 */

import {
  useDelegation,
  type DelegationBinding,
} from "@/contexts/delegation-context"

export interface UseDelegatedSubSessionResult {
  binding: DelegationBinding | undefined
}

export function useDelegatedSubSession(
  parentToolUseId: string,
  options?: {
    /**
     * A broker task id to resolve the binding by when `parentToolUseId`
     * matches none. Set by `DelegationResumeRow`: `resume_delegation`
     * re-binds the child to the ORIGINAL `delegate_to_agent` call's
     * tool_use_id, so the resume call's own id is never a binding key — the
     * task id in its arguments is the only handle it has.
     */
    fallbackTaskId?: string | null
  }
): UseDelegatedSubSessionResult {
  const fallbackTaskId = options?.fallbackTaskId ?? null
  const { findByParentToolUseId, findByTaskId } = useDelegation()
  const binding =
    findByParentToolUseId(parentToolUseId) ??
    (fallbackTaskId ? findByTaskId(fallbackTaskId) : undefined)
  return { binding }
}
