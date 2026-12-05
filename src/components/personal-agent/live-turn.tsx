"use client"

/**
 * The personal agent's live connection, as its page uses it: attached
 * read-only (`attachDelegationChild`, an identity parent mapping, as the task
 * transcript viewer does — the page never spawns or disconnects it), for the
 * prompts the agent may be parked on: a permission request, a question, a
 * plan approval. They are answered through the personal agent's own
 * commands, so its timeline records the answers.
 *
 * The reply itself is not read from here: the engine builds it from the same
 * events and pushes the step it is on (`replyView`).
 */

import { useEffect, useMemo } from "react"
import { toast } from "sonner"

import { AskQuestionCard } from "@/components/chat/ask-question-card"
import { PermissionDialog } from "@/components/chat/permission-dialog"
import { PlanApprovalCard } from "@/components/chat/plan-approval-card"
import { useConnectionStateById } from "@/components/message/live-transcript-view"
import { useAcpActions } from "@/contexts/acp-connections-context"
import { useBotId } from "@/contexts/personal-agent-context"
import {
  personalAgentAnswerPlan,
  personalAgentAnswerQuestion,
  personalAgentRespondPermission,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"

import {
  CardIgnoreButton,
  IgnoredFold,
  useIgnoredPrompts,
} from "./ignored-actions"
import { usePageScope } from "./shared"

/** Attach the page to the personal agent's live connection while it exists. */
export function usePersonalAgentAttachment(
  connectionId: string | null,
  agentType: AgentType | null
) {
  const { attachDelegationChild, detachDelegationChild } = useAcpActions()
  useEffect(() => {
    if (!connectionId || !agentType) return
    attachDelegationChild({
      connectionId,
      parentConnectionId: connectionId,
      parentToolUseId: `personal-agent-${connectionId}`,
      agentType,
      // The page opens onto whatever the session is doing now.
      hydrate: true,
    })
    return () => detachDelegationChild(connectionId)
  }, [connectionId, agentType, attachDelegationChild, detachDelegationChild])
}

/** The prompt the agent is parked on, answered through the personal agent so
 *  the timeline keeps the answer. */
export function BlockingPrompts({
  connectionId,
  agentType,
  questionsShown,
}: {
  connectionId: string
  agentType: AgentType
  /** Questions the reply already shows as choice cards (by question id):
   *  only one the timeline has not recorded is drawn here. */
  questionsShown?: ReadonlySet<string>
}) {
  const conn = useConnectionStateById(connectionId)
  const botId = useBotId()
  const { rowsById } = usePageScope()
  // One the owner ignored as it stands, by its row: folded away.
  const ignored = useIgnoredPrompts()
  // Each prompt's row on the timeline, by what it was asked under: what
  // its [Ignore] lets go of.
  const promptRows = useMemo(() => {
    const out = new Map<string, number>()
    for (const r of rowsById.values()) {
      if ((r.kind === "permission" || r.kind === "question") && r.ref_id) {
        out.set(r.ref_id, r.id)
      }
    }
    return out
  }, [rowsById])
  if (!conn) return null
  const fail = (error: unknown) => toast.error(toErrorMessage(error))
  const fold = (id: string, prompt: React.ReactNode) =>
    ignored.has(id) ? (
      <IgnoredFold band={false} contentClassName="min-w-0">
        {prompt}
      </IgnoredFold>
    ) : (
      <div className="flex min-w-0 flex-col gap-1">
        {prompt}
        <div className="flex empty:hidden">
          <CardIgnoreButton
            rowId={promptRows.get(id) ?? null}
            askedUnder={id}
          />
        </div>
      </div>
    )
  return (
    <>
      {conn.pendingPermission
        ? fold(
            conn.pendingPermission.request_id,
            <PermissionDialog
              permission={conn.pendingPermission}
              agentType={agentType}
              onRespond={(requestId, optionId) => {
                personalAgentRespondPermission(
                  requestId,
                  optionId,
                  botId
                ).catch(fail)
              }}
            />
          )
        : null}
      {conn.pendingAskQuestion &&
      !questionsShown?.has(conn.pendingAskQuestion.question_id)
        ? fold(
            conn.pendingAskQuestion.question_id,
            <AskQuestionCard
              question={conn.pendingAskQuestion}
              onAnswer={(questionId, answer) =>
                personalAgentAnswerQuestion(questionId, answer, botId)
              }
            />
          )
        : null}
      {conn.pendingPlanApproval
        ? fold(
            conn.pendingPlanApproval.approval_id,
            <PlanApprovalCard
              approval={conn.pendingPlanApproval}
              onAnswer={(approvalId, answer) =>
                personalAgentAnswerPlan(approvalId, answer, botId)
              }
            />
          )
        : null}
    </>
  )
}
