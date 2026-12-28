"use client"

import { useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { ListTodoIcon, Loader2 } from "lucide-react"

import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import {
  BlockingCardCollapseButton,
  firstNonEmptyLine,
  useBlockingCardCollapse,
} from "@/components/chat/blocking-card-collapse"
import {
  APPROVAL_BODY,
  APPROVAL_OPTIONS,
  useApprovalView,
  useRequestAnswer,
  type RequestResponder,
} from "@/components/chat/permission-dialog"
import { cn } from "@/lib/utils"
import { MessageResponse } from "@/components/ai-elements/message"
import {
  declineAnswer,
  hasRejectOption,
  optionAnswer,
  type ApprovalRequest,
} from "@/lib/permission-request"
import type {
  AgentType,
  PendingPlanApprovalState,
  PlanApprovalAnswer,
  PlanApprovalDecision,
} from "@/lib/types"

interface PlanApprovalCardProps {
  /** The awaiting-decision plan approval. The shell renders this card only when
   *  an approval is pending, so the prop is always present. */
  approval: PendingPlanApprovalState
  /** Resolves the parked `exit_plan_mode` ext request. Returns a promise so the
   *  card can hold an in-flight state and surface a retryable error on failure. */
  onAnswer: (
    approvalId: string,
    answer: PlanApprovalAnswer
  ) => void | Promise<void>
}

/**
 * Grok plan-mode approval card. When the agent finishes planning it calls
 * `exit_plan_mode` and BLOCKS on the user's decision; this renders the plan above
 * the composer with Approve / Request-changes / Abandon actions (mirroring Grok's
 * own TUI approval bar). "Request changes" reveals a textarea for freeform
 * revision notes. Modeled on `AskQuestionCard`'s in-flight/disable pattern: on
 * success the host drops the approval and unmounts this card, so controls stay
 * disabled rather than flashing back on. An open plan request renders through
 * {@link PlanRequestCard} instead.
 */
export function PlanApprovalCard({
  approval,
  onAnswer,
}: PlanApprovalCardProps) {
  const t = useTranslations("Folder.chat.planApproval")
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState(false)
  const [changesOpen, setChangesOpen] = useState(false)
  const [feedback, setFeedback] = useState("")
  const inFlight = useRef(false)

  const plan = approval.plan_markdown.trim()
  // Folded, the header says which plan: its first line with any text, past
  // the Markdown markers a line opens with.
  const planLead = firstNonEmptyLine(plan, (line) =>
    line.replace(/^[#>*\-\s]+/, "")
  )
  const collapse = useBlockingCardCollapse(approval.approval_id, {
    locked: submitting,
  })

  // Run a decision round-trip, holding the card in an in-flight state until it
  // resolves. On failure re-enable and surface a retryable error.
  const run = async (answer: PlanApprovalAnswer) => {
    if (inFlight.current) return
    inFlight.current = true
    setSubmitting(true)
    setError(false)
    try {
      await onAnswer(approval.approval_id, answer)
      inFlight.current = false
    } catch {
      setError(true)
      setSubmitting(false)
      inFlight.current = false
      // Locked open while it was out, so this is only a safeguard.
      collapse.expand()
    }
  }

  const decide = (decision: PlanApprovalDecision, fb?: string) =>
    void run({ decision, feedback: fb ?? null })

  const locked = submitting

  return (
    <div
      role="group"
      aria-label={t("title")}
      className={cn(
        "w-full rounded-lg border border-border/60 bg-card/60",
        collapse.collapsed ? "px-4 py-2.5" : "space-y-3 p-4"
      )}
    >
      <div className="flex items-center gap-1.5 text-sm font-medium text-foreground">
        <ListTodoIcon className="size-4 shrink-0 text-muted-foreground" />
        <span className="shrink-0">{t("title")}</span>
        {collapse.collapsed && planLead ? (
          <span className="min-w-0 truncate font-normal text-muted-foreground">
            <span aria-hidden> · </span>
            {planLead}
          </span>
        ) : null}
        <BlockingCardCollapseButton collapse={collapse} className="ms-auto" />
      </div>

      {/* Folded, hidden rather than unmounted: the plan's scroll position and
          the revision notes being written are still there on opening. */}
      <div
        id={collapse.bodyId}
        hidden={collapse.collapsed}
        className="space-y-3"
      >
        {plan ? (
          <div className="prose prose-sm max-h-80 max-w-none overflow-auto rounded-md border border-border/60 bg-muted/30 px-3.5 py-3 text-sm dark:prose-invert [&_ol]:list-inside [&_ul]:list-inside">
            <MessageResponse>{plan}</MessageResponse>
          </div>
        ) : (
          <p className="rounded-md border border-dashed border-border/60 px-3 py-4 text-sm text-muted-foreground">
            {t("emptyPlan")}
          </p>
        )}

        {changesOpen ? (
          <div className="space-y-2">
            <Textarea
              value={feedback}
              onChange={(e) => setFeedback(e.target.value)}
              placeholder={t("feedbackPlaceholder")}
              disabled={locked}
              rows={3}
              autoFocus
            />
            <div className="flex items-center justify-end gap-2">
              <Button
                variant="ghost"
                size="sm"
                disabled={locked}
                onClick={() => setChangesOpen(false)}
              >
                {t("cancel")}
              </Button>
              <Button
                size="sm"
                disabled={locked || !feedback.trim()}
                onClick={() => decide("request_changes", feedback.trim())}
              >
                {submitting && <Loader2 className="size-3.5 animate-spin" />}
                {t("sendChanges")}
              </Button>
            </div>
          </div>
        ) : (
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              disabled={locked}
              onClick={() => decide("approve")}
            >
              {submitting && <Loader2 className="size-3.5 animate-spin" />}
              {t("approve")}
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={locked}
              onClick={() => setChangesOpen(true)}
            >
              {t("requestChanges")}
            </Button>
            <Button
              variant="destructive"
              size="sm"
              disabled={locked}
              onClick={() => decide("abandon")}
            >
              {t("abandon")}
            </Button>
          </div>
        )}

        {error && (
          <p className="text-xs text-destructive">{t("submitError")}</p>
        )}
      </div>
    </div>
  )
}

/**
 * An open plan approval (`subject: plan`): the plan above the agent's own
 * options — each continuing in the mode it names, worded here where the agent
 * gave it no words of its own — plus "Request changes",
 * which declines with the revision notes as feedback. When the agent offers no
 * rejection of its own, "Abandon" declines without any, so the card can always
 * be declined. Locked once an answer is out, and for good once it went
 * through: the card goes when the request is resolved or withdrawn.
 */
export function PlanRequestCard({
  request,
  onRespond,
  agentType,
}: {
  request: ApprovalRequest
  onRespond: RequestResponder
  /** Which agent asked, for saying its options in the user's language. */
  agentType?: AgentType | null
}) {
  const t = useTranslations("Folder.chat.planApproval")
  const view = useApprovalView(request, agentType)
  const answer = useRequestAnswer(request.request_id, onRespond)
  const [changesOpen, setChangesOpen] = useState(false)
  const [feedback, setFeedback] = useState("")
  const locked = answer.sending

  const plan = (view.detail ?? "").trim()
  const planLead = firstNonEmptyLine(plan, (line) =>
    line.replace(/^[#>*\-\s]+/, "")
  )
  const collapse = useBlockingCardCollapse(request.request_id, { locked })

  return (
    <div
      role="group"
      aria-label={t("title")}
      className={cn(
        "w-full rounded-lg border border-border/60 bg-card/60",
        collapse.collapsed ? "px-4 py-2.5" : "space-y-3 p-4"
      )}
    >
      <div className="flex items-center gap-1.5 text-sm font-medium text-foreground">
        <ListTodoIcon className="size-4 shrink-0 text-muted-foreground" />
        <span className="shrink-0">{t("title")}</span>
        {collapse.collapsed && planLead ? (
          <span className="min-w-0 truncate font-normal text-muted-foreground">
            <span aria-hidden> · </span>
            {planLead}
          </span>
        ) : null}
        <BlockingCardCollapseButton collapse={collapse} className="ms-auto" />
      </div>

      <div
        id={collapse.bodyId}
        hidden={collapse.collapsed}
        className={cn(APPROVAL_BODY, "gap-3")}
      >
        {plan ? (
          <div className="prose prose-sm max-h-80 max-w-none overflow-auto rounded-md border border-border/60 bg-muted/30 px-3.5 py-3 text-sm dark:prose-invert [&_ol]:list-inside [&_ul]:list-inside">
            <MessageResponse>{plan}</MessageResponse>
          </div>
        ) : (
          <p className="rounded-md border border-dashed border-border/60 px-3 py-4 text-sm text-muted-foreground">
            {t("emptyPlan")}
          </p>
        )}

        {changesOpen ? (
          <div className="space-y-2">
            <Textarea
              value={feedback}
              onChange={(e) => setFeedback(e.target.value)}
              placeholder={t("feedbackPlaceholder")}
              disabled={locked}
              rows={3}
              autoFocus
            />
            <div className="flex items-center justify-end gap-2">
              <Button
                variant="ghost"
                size="sm"
                disabled={locked}
                onClick={() => setChangesOpen(false)}
              >
                {t("cancel")}
              </Button>
              <Button
                size="sm"
                disabled={locked || !feedback.trim()}
                onClick={() => answer.send(declineAnswer(feedback))}
              >
                {locked && <Loader2 className="size-3.5 animate-spin" />}
                {t("sendChanges")}
              </Button>
            </div>
          </div>
        ) : (
          <div className={cn(APPROVAL_OPTIONS, "items-center")}>
            {view.options.map((option) => (
              <Button
                key={option.optionId}
                size="sm"
                variant={option.emphasized ? "default" : "outline"}
                className="h-auto min-h-8 max-w-full text-start wrap-anywhere whitespace-pre-wrap"
                title={option.description ?? undefined}
                disabled={locked}
                onClick={() => answer.send(optionAnswer(option.optionId))}
              >
                {option.label || t("approve")}
              </Button>
            ))}
            <Button
              variant="outline"
              size="sm"
              disabled={locked}
              onClick={() => setChangesOpen(true)}
            >
              {t("requestChanges")}
            </Button>
            {!hasRejectOption(view) && (
              <Button
                variant="destructive"
                size="sm"
                disabled={locked}
                onClick={() => answer.send(declineAnswer())}
              >
                {t("abandon")}
              </Button>
            )}
          </div>
        )}

        {answer.state === "failed" && (
          <p role="alert" className="text-xs text-destructive">
            {t("submitError")}
          </p>
        )}
      </div>
    </div>
  )
}
