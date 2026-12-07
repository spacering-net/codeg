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

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AskQuestionCard } from "@/components/chat/ask-question-card"
import { PermissionDialog } from "@/components/chat/permission-dialog"
import { PlanApprovalCard } from "@/components/chat/plan-approval-card"
import {
  useAcpActions,
  useConnectionStore,
  type ConnectionState,
} from "@/contexts/acp-connections-context"
import { useBotId } from "@/contexts/personal-agent-context"
import {
  personalAgentAnswerPlan,
  personalAgentAnswerQuestion,
  personalAgentRespondPermission,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { permissionRefusalOf } from "@/lib/extensions/acp-compat"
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

type Prompts = Pick<
  ConnectionState,
  "pendingPermission" | "pendingAskQuestion" | "pendingPlanApproval"
>

/** The prompts connection `connectionId` is parked on (`null`: no such
 *  connection), held as one object until one of them changes: its every
 *  event — each few words of a reply — changes the connection, and drew the
 *  prompts again each time. */
function usePendingPrompts(connectionId: string): Prompts | null {
  const store = useConnectionStore()
  const held = useRef<Prompts | null>(null)
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribeKey(connectionId, onChange),
    [store, connectionId]
  )
  const read = useCallback((): Prompts | null => {
    const conn = store.getConnection(connectionId)
    if (!conn) return null
    const last = held.current
    if (
      last &&
      last.pendingPermission === conn.pendingPermission &&
      last.pendingAskQuestion === conn.pendingAskQuestion &&
      last.pendingPlanApproval === conn.pendingPlanApproval
    ) {
      return last
    }
    const next = {
      pendingPermission: conn.pendingPermission,
      pendingAskQuestion: conn.pendingAskQuestion,
      pendingPlanApproval: conn.pendingPlanApproval,
    }
    held.current = next
    return next
  }, [store, connectionId])
  return useSyncExternalStore(subscribe, read, read)
}

/** The prompt the agent is parked on, answered through the personal agent so
 *  the timeline keeps the answer. */
export function BlockingPrompts({
  connectionId,
  agentType,
  questionsShown,
  only,
  except,
  anchor,
}: {
  connectionId: string
  agentType: AgentType
  /** Questions the reply already shows as choice cards (by question id):
   *  only one the timeline has not recorded is drawn here. */
  questionsShown?: ReadonlySet<string>
  /** Only these prompts (by request, question or approval id): the ones a
   *  part of a turn laid out by step holds, where they came. */
  only?: ReadonlySet<string>
  /** Not these: drawn where they came, in a part of their own turn. */
  except?: ReadonlySet<string>
  /** The row a prompt drawn here stands for, when it is drawn where it
   *  came: a jump to that row lands on the prompt itself. */
  anchor?: number
}) {
  const conn = usePendingPrompts(connectionId)
  const botId = useBotId()
  const tExt = useTranslations("extensions.X3")
  const { rowsById } = usePageScope()
  // An answer the request did not take (plan deltas D52: an extension's
  // answer may not settle it): the card stays, with the reason under it.
  const [refusal, setRefusal] = useState<{
    requestId: string
    reason: string
  } | null>(null)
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
  const drawn = (id: string) =>
    (only == null || only.has(id)) && !except?.has(id)
  const fail = (error: unknown) => toast.error(toErrorMessage(error))
  const fold = (id: string, prompt: React.ReactNode) =>
    ignored.has(id) ? (
      anchor != null ? (
        <div data-row-id={anchor} className="min-w-0">
          <IgnoredFold band={false} contentClassName="min-w-0">
            {prompt}
          </IgnoredFold>
        </div>
      ) : (
        <IgnoredFold band={false} contentClassName="min-w-0">
          {prompt}
        </IgnoredFold>
      )
    ) : (
      <div data-row-id={anchor} className="flex min-w-0 flex-col gap-1">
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
      {conn.pendingPermission && drawn(conn.pendingPermission.request_id)
        ? fold(
            conn.pendingPermission.request_id,
            <>
              <PermissionDialog
                permission={conn.pendingPermission}
                agentType={agentType}
                onRespond={(requestId, optionId) => {
                  setRefusal(null)
                  personalAgentRespondPermission(
                    requestId,
                    optionId,
                    botId
                  ).catch((e: unknown) => {
                    const reason = permissionRefusalOf(e)
                    if (reason === null) fail(e)
                    else setRefusal({ requestId, reason })
                  })
                }}
              />
              {refusal &&
              refusal.requestId === conn.pendingPermission.request_id ? (
                <p
                  role="alert"
                  className="text-xs break-words text-destructive"
                >
                  {tExt("answerRefused", { reason: refusal.reason })}
                </p>
              ) : null}
            </>
          )
        : null}
      {conn.pendingAskQuestion &&
      !questionsShown?.has(conn.pendingAskQuestion.question_id) &&
      drawn(conn.pendingAskQuestion.question_id)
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
      {conn.pendingPlanApproval && drawn(conn.pendingPlanApproval.approval_id)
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
