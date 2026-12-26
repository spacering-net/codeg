"use client"

/**
 * An agent asking whether it may trust a folder, or something that folder
 * brings along: its hooks, its MCP servers, files it imports. The options are
 * the agent's own, in its own order; the answer goes back to the agent, which
 * keeps it where its terminal keeps it.
 */

import { useMemo } from "react"
import { useTranslations } from "next-intl"
import { FolderOpen, ShieldQuestion } from "lucide-react"

import { MessageResponse } from "@/components/ai-elements/message"
import {
  BlockingCardCollapseButton,
  useBlockingCardCollapse,
} from "@/components/chat/blocking-card-collapse"
import {
  useRequestAnswer,
  type RequestResponder,
} from "@/components/chat/permission-dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import type { AgentRequest, ApprovalSubject } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import {
  approvalView,
  declineAnswer,
  hasRejectOption,
  optionAnswer,
  type ApprovalRequest,
} from "@/lib/permission-request"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

const TRUST_SUBJECTS = [
  "workspace_trust",
  "hooks",
  "mcp_servers",
  "external_imports",
] as const satisfies readonly ApprovalSubject[]
type TrustSubject = (typeof TRUST_SUBJECTS)[number]

export type TrustRequest = ApprovalRequest & { subject: TrustSubject }

/** Whether a request asks for trust, which has this card. */
export function isTrustRequest(request: AgentRequest): request is TrustRequest {
  return (
    request.type === "approval" &&
    (TRUST_SUBJECTS as readonly ApprovalSubject[]).includes(request.subject)
  )
}

export function TrustCard({
  request,
  onRespond,
  agentType,
  queued = 0,
}: {
  request: TrustRequest
  onRespond: RequestResponder
  /** Which agent asks, to name it. */
  agentType?: AgentType | null
  /** Approvals waiting behind this one. */
  queued?: number
}) {
  const t = useTranslations("WorkspaceTrust.card")
  const tPermission = useTranslations("Folder.chat.permissionDialog")
  const tRequests = useTranslations("AgentRequests")
  const answer = useRequestAnswer(request.request_id, onRespond)
  const collapse = useBlockingCardCollapse(request.request_id, {
    locked: answer.sending,
  })
  const view = useMemo(() => approvalView(request), [request])
  // Options that explain themselves read as a list, each with its words
  // under it.
  const described = view.options.some((option) => option.description !== null)
  const title = view.title.trim() || t(`title.${request.subject}`)

  return (
    <div
      role="group"
      aria-label={title}
      data-testid="trust-card"
      className="mx-4 mb-3 rounded-xl border border-border/70 bg-card/95 p-3 shadow-sm"
    >
      <div
        className={cn(
          "flex justify-between gap-2",
          collapse.collapsed ? "items-center" : "items-start"
        )}
      >
        <div className="min-w-0 space-y-1">
          <div className="flex items-center gap-1.5 text-sm font-medium">
            <ShieldQuestion className="size-4 shrink-0 text-amber-500" />
            <span className={collapse.collapsed ? "truncate" : undefined}>
              {title}
            </span>
          </div>
          {collapse.collapsed ? null : (
            <p className="text-xs text-muted-foreground">
              {agentType
                ? t("kept", { agent: getAgentLabel(agentType) })
                : t("keptUnnamed")}
            </p>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {queued > 0 ? (
            <Badge variant="secondary" className="text-3xs tabular-nums">
              {tPermission("queuedCount", { count: queued })}
            </Badge>
          ) : null}
          <BlockingCardCollapseButton collapse={collapse} />
        </div>
      </div>

      <div id={collapse.bodyId} hidden={collapse.collapsed}>
        <div className="mt-3 max-h-[min(36vh,18rem)] space-y-2 overflow-y-auto pe-1 text-xs">
          {view.path ? (
            <div className="flex items-center gap-2 rounded-md border border-border/60 bg-muted/20 p-2">
              <FolderOpen
                className="size-3.5 shrink-0 text-muted-foreground"
                aria-hidden="true"
              />
              <span
                className="break-all font-mono text-foreground/90"
                dir="ltr"
              >
                {view.path}
              </span>
            </div>
          ) : null}
          {view.entries.length > 0 ? (
            <div className="space-y-1 rounded-md border border-border/60 bg-muted/20 p-2">
              <p className="text-muted-foreground">
                {t(`entries.${request.subject}`)}
              </p>
              <ul className="space-y-1">
                {view.entries.map((entry, index) => (
                  <li
                    key={`${index}:${entry}`}
                    className="break-all font-mono text-foreground/90"
                    dir="ltr"
                  >
                    {entry}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {view.detail ? (
            <div className="rounded-md border border-border/60 bg-muted/20 p-2 text-foreground/90">
              <MessageResponse>{view.detail}</MessageResponse>
            </div>
          ) : null}
        </div>

        <div
          className={cn(
            "mt-3 flex gap-2",
            described ? "flex-col items-stretch" : "flex-wrap"
          )}
        >
          {view.options.map((option) => (
            <Button
              key={option.optionId}
              variant={option.emphasized ? "default" : "outline"}
              className={cn(
                "h-auto min-h-9 whitespace-normal wrap-break-word text-start",
                described && "flex-col items-start gap-0.5 py-1.5"
              )}
              disabled={answer.sending}
              onClick={() => answer.send(optionAnswer(option.optionId))}
            >
              <span>{option.label}</span>
              {option.description ? (
                <span className="text-xs font-normal opacity-80">
                  {option.description}
                </span>
              ) : null}
            </Button>
          ))}
          {/* Every card can be declined: when the agent offers no rejection
              of its own, the card adds one. */}
          {hasRejectOption(view) ? null : (
            <Button
              variant="outline"
              className="h-auto min-h-9"
              disabled={answer.sending}
              onClick={() => answer.send(declineAnswer())}
            >
              {tRequests("decline")}
            </Button>
          )}
        </div>
        {answer.state === "failed" ? (
          <p role="alert" className="mt-2 text-xs text-destructive">
            {tPermission("respondFailed")}
          </p>
        ) : null}
      </div>
    </div>
  )
}
