"use client"

/**
 * A conversation's open requests as cards — approvals, questions, plan
 * approvals, forms and links — each answered through `respondToRequest` on
 * the connection the conversation runs on.
 *
 * {@link RequestCard} picks the card for one request; the conversation panel
 * (`ConversationShell`) lays those out above its composer. For answering a
 * session from outside its own conversation panel — the read-only transcript
 * viewers (`LiveTranscriptView`), the row of an agent the conversation started
 * and the assistant page —
 * {@link ConnectionBlockingPrompts} renders the same cards in a column,
 * answered through that session's own connection id.
 */

import { memo, useCallback, useMemo } from "react"

import { QuestionRequestCard } from "@/components/chat/ask-question-card"
import { PermissionDialog } from "@/components/chat/permission-dialog"
import { PlanRequestCard } from "@/components/chat/plan-approval-card"
import { QuestionDialog } from "@/components/chat/question-dialog"
import { RequestFormCard } from "@/components/chat/request-form-card"
import { isTrustRequest, TrustCard } from "@/components/chat/trust-card"
import { readKeptQuestions, useKeptQuestions } from "@/hooks/use-kept-questions"
import type {
  AgentRequest,
  RequestAnswer,
  RespondOutcome,
} from "@/lib/agent-contract"
import { respondToRequest } from "@/lib/api/transcript"
import type { BlockingPrompts } from "@/lib/blocking-prompts"
import { isKeptQuestion } from "@/lib/kept-questions"
import { isFreeTextQuestion, requestCardKind } from "@/lib/permission-request"
import type { AgentType } from "@/lib/types"
import {
  selectOpenRequests,
  selectRowId,
} from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

const NO_REQUESTS: AgentRequest[] = []

/** A conversation's open requests, oldest first, with the questions it still
 *  asks while it has no connection to show them; the same empty list while
 *  there is no conversation. */
export function useOpenRequests(
  conversationId: number | null | undefined
): AgentRequest[] {
  const open = useConversationRuntimeStore((state) =>
    conversationId != null
      ? selectOpenRequests(state, conversationId)
      : NO_REQUESTS
  )
  const rowId = useConversationRuntimeStore((state) =>
    conversationId != null ? selectRowId(state, conversationId) : null
  )
  const kept = useKeptQuestions(rowId, open)
  return useMemo(() => {
    if (kept === null) return open
    const still = new Set(kept.map((question) => question.request_id))
    const shown = new Set(open.map((request) => request.request_id))
    const more = kept.filter((question) => !shown.has(question.request_id))
    // One settled elsewhere stays on a connection that ended before it heard.
    const left = open.filter(
      (request) => !isKeptQuestion(request) || still.has(request.request_id)
    )
    return more.length > 0 || left.length < open.length
      ? [...more, ...left]
      : open
  }, [kept, open])
}

/**
 * Answer `request` on `connectionId` — the broker's compare-and-swap: only
 * the first answer wins, and `already_resolved` / `gone` are outcomes, not
 * errors (no toast; the card goes when the store drops the request). Rejects
 * only when the answer couldn't be sent, which the card shows inline. A
 * question the backend keeps takes no connection.
 */
export function answerRequest(
  connectionId: string | null | undefined,
  request: AgentRequest,
  answer: RequestAnswer
): Promise<RespondOutcome> {
  if (isKeptQuestion(request)) {
    return respondToRequest(
      connectionId ?? "",
      request.request_id,
      answer
    ).finally(readKeptQuestions)
  }
  if (!connectionId) {
    return Promise.reject(new Error("no connection to answer the request on"))
  }
  return respondToRequest(connectionId, request.request_id, answer)
}

export type RequestAnswerer = (
  request: AgentRequest,
  answer: RequestAnswer
) => void | Promise<unknown>

interface RequestCardProps {
  request: AgentRequest
  /** The conversation it is open in, for the tool call an approval is about. */
  conversationId: number | null
  onRespond: RequestAnswerer
  /** Which agent asked, for saying its options in the user's language. */
  agentType?: AgentType | null
  /** Approvals waiting behind this one. */
  queued?: number
}

/** The card for one open request. */
export function RequestCard({
  request,
  conversationId,
  onRespond,
  agentType,
  queued,
}: RequestCardProps) {
  const respond = useCallback(
    (answer: RequestAnswer) => onRespond(request, answer),
    [onRespond, request]
  )
  switch (requestCardKind(request)) {
    case "plan":
      return request.type === "approval" ? (
        <PlanRequestCard
          key={request.request_id}
          request={request}
          onRespond={respond}
          agentType={agentType}
        />
      ) : null
    case "question":
      if (request.type !== "question") return null
      return isFreeTextQuestion(request) ? (
        <QuestionDialog request={request} onRespond={respond} />
      ) : (
        <QuestionRequestCard request={request} onRespond={respond} />
      )
    case "form":
    case "url":
      return request.type === "form" || request.type === "url" ? (
        <RequestFormCard
          key={request.request_id}
          request={request}
          onRespond={respond}
        />
      ) : null
    default:
      if (isTrustRequest(request)) {
        return (
          <TrustCard
            key={request.request_id}
            request={request}
            onRespond={respond}
            queued={queued}
            agentType={agentType}
          />
        )
      }
      return (
        <PermissionDialog
          request={request}
          conversationId={conversationId}
          onRespond={respond}
          queued={queued}
          agentType={agentType}
        />
      )
  }
}

interface Props {
  /** The connection the requests are open on — and the one every answer goes
   *  to. `null`: only questions the backend keeps wait. */
  connectionId: string | null
  prompts: BlockingPrompts
  /** Which agent asked, for saying its options in the user's language. */
  agentType?: AgentType | null
  /** Wraps each card. */
  itemClassName?: string
}

function ConnectionBlockingPromptsImpl({
  connectionId,
  prompts,
  agentType,
  itemClassName,
}: Props) {
  const onRespond = useCallback(
    // Handed back: the card waits on it and shows a failure inline.
    (request: AgentRequest, answer: RequestAnswer) =>
      answerRequest(connectionId, request, answer),
    [connectionId]
  )
  const shown = [
    prompts.permission,
    prompts.question,
    prompts.plan,
    prompts.form,
  ].filter((request): request is AgentRequest => request !== null)

  return (
    <>
      {shown.map((request) => (
        <div key={request.request_id} className={itemClassName}>
          <RequestCard
            request={request}
            conversationId={prompts.conversationId}
            onRespond={onRespond}
            agentType={agentType}
            queued={request === prompts.permission ? prompts.queued : 0}
          />
        </div>
      ))}
    </>
  )
}

// Memoized: the hosts re-render with their transcripts, the prompts only when
// the conversation asks something else.
export const ConnectionBlockingPrompts = memo(ConnectionBlockingPromptsImpl)
