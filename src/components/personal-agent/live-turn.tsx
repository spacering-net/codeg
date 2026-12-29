"use client"

/**
 * The personal agent's live connection, as its page uses it: attached
 * read-only (`attachDelegationChild`, an identity parent mapping, as the task
 * transcript viewer does — the page never spawns or disconnects it), for the
 * requests the agent may be parked on: an approval, a question, a plan
 * approval, a form. They are answered with `respondToRequest` on that
 * connection, as every other surface answers them.
 *
 * The reply itself is not read from here: the engine builds it from the same
 * events and pushes the step it is on (`replyView`).
 */

import { Fragment, useCallback, useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  answerRequest,
  RequestCard,
} from "@/components/chat/connection-blocking-prompts"
import { useAcpActions } from "@/contexts/acp-connections-context"
import { usePersonalAgent } from "@/contexts/personal-agent-context"
import type { AgentRequest, RequestAnswer } from "@/lib/agent-contract"
import { toErrorMessage } from "@/lib/app-error"
import { blockingPrompts } from "@/lib/blocking-prompts"
import { permissionRefusalOf } from "@/lib/extensions/acp-compat"
import type { AgentType } from "@/lib/types"
import {
  selectConversationIdByConnection,
  selectOpenRequests,
} from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

import {
  CardIgnoreButton,
  IgnoredFold,
  useIgnoredPrompts,
} from "./ignored-actions"
import { usePageScope } from "./shared"

/** Attach the page to the personal agent's live connection while it exists,
 *  its transcript shown in the conversation of the segment it runs. */
export function usePersonalAgentAttachment(
  connectionId: string | null,
  agentType: AgentType | null
) {
  const { attachDelegationChild, detachDelegationChild, bindTranscriptView } =
    useAcpActions()
  const { snapshot } = usePersonalAgent()
  const conversationId = snapshot?.status.segment?.conversation_id ?? null
  // Bound under the connection's own key (an attached child lives under its
  // connection id), so the snapshot — and the requests the agent was already
  // parked on before the page opened — loads into its conversation with no
  // view of it mounted.
  useEffect(() => {
    if (!connectionId || conversationId == null) return
    return bindTranscriptView(connectionId, conversationId)
  }, [connectionId, conversationId, bindTranscriptView])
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

const NO_REQUESTS: AgentRequest[] = []

/** The open requests of the conversation connection `connectionId` runs,
 *  oldest first, and that conversation (`null`: none this window holds). */
function useConnectionRequests(connectionId: string): {
  conversationId: number | null
  requests: AgentRequest[]
} {
  const conversationId = useConversationRuntimeStore((state) =>
    selectConversationIdByConnection(state, connectionId)
  )
  const requests = useConversationRuntimeStore((state) =>
    conversationId != null
      ? selectOpenRequests(state, conversationId)
      : NO_REQUESTS
  )
  return { conversationId, requests }
}

/** The requests the agent is parked on, answered on its own connection. */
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
  /** Questions the reply already shows as choice cards (by request id):
   *  only one the timeline has not recorded is drawn here. */
  questionsShown?: ReadonlySet<string>
  /** Only these prompts (by request id): the ones a part of a turn laid out
   *  by step holds, where they came. */
  only?: ReadonlySet<string>
  /** Not these: drawn where they came, in a part of their own turn. */
  except?: ReadonlySet<string>
  /** The row a prompt drawn here stands for, when it is drawn where it
   *  came: a jump to that row lands on the prompt itself. */
  anchor?: number
}) {
  const { conversationId, requests } = useConnectionRequests(connectionId)
  const prompts = useMemo(
    () => blockingPrompts(requests, conversationId),
    [requests, conversationId]
  )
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
  const onRespond = useCallback(
    (request: AgentRequest, answer: RequestAnswer) => {
      setRefusal(null)
      return answerRequest(connectionId, request, answer).catch(
        (e: unknown) => {
          // Shown under the card (the card's own line says it didn't go):
          // an extension's refusal names its reason, anything else toasts.
          const reason = permissionRefusalOf(e)
          if (reason === null) toast.error(toErrorMessage(e))
          else setRefusal({ requestId: request.request_id, reason })
          throw e
        }
      )
    },
    [connectionId]
  )
  if (!prompts) return null
  const drawn = (id: string) =>
    (only == null || only.has(id)) && !except?.has(id)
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
  const shown = [
    prompts.permission,
    prompts.question,
    prompts.plan,
    prompts.form,
  ].filter(
    (request): request is AgentRequest =>
      request !== null &&
      drawn(request.request_id) &&
      // A question the reply already shows as a choice card is answered
      // there.
      !(request.type === "question" && questionsShown?.has(request.request_id))
  )
  return (
    <>
      {shown.map((request) => (
        <Fragment key={request.request_id}>
          {fold(
            request.request_id,
            <>
              <RequestCard
                request={request}
                conversationId={conversationId}
                onRespond={onRespond}
                agentType={agentType}
                queued={request === prompts.permission ? prompts.queued : 0}
              />
              {refusal && refusal.requestId === request.request_id ? (
                <p
                  role="alert"
                  className="text-xs break-words text-destructive"
                >
                  {tExt("answerRefused", { reason: refusal.reason })}
                </p>
              ) : null}
            </>
          )}
        </Fragment>
      ))}
    </>
  )
}
