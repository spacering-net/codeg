"use client"

import { useCallback, useMemo, useRef } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowRightLeft,
  FilePlus,
  FileText,
  FolderOpen,
  Globe,
  ListChecks,
  Search,
  ShieldAlert,
  ShieldQuestion,
  Terminal,
  Trash2,
} from "lucide-react"
import { Button } from "@/components/ui/button"
import { Badge } from "@/components/ui/badge"
import { CodeBlock } from "@/components/ai-elements/code-block"
import { UnifiedDiffPreview } from "@/components/diff/unified-diff-preview"
import { MessageResponse } from "@/components/ai-elements/message"
import {
  BlockingCardCollapseButton,
  isPromiseLike,
  useBlockingCardCollapse,
  useBlockingCardResponse,
  type BlockingCardResponseState,
} from "@/components/chat/blocking-card-collapse"
import type {
  AgentRequest,
  Item,
  ItemId,
  RequestAnswer,
} from "@/lib/agent-contract"
import { PermissionAnswerRefusedError } from "@/lib/extensions/acp-compat"
import {
  approvalView,
  declineAnswer,
  hasRejectOption,
  optionAnswer,
  toolPreview,
  vocabularyOptions,
  type ApprovalRequest,
  type ApprovalView,
  type ToolPreview,
} from "@/lib/permission-request"
import { useAgentVocabulary } from "@/hooks/use-agent-vocabulary"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"
import { selectTranscriptItem } from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

/** How a card hands its answer to the host: a promise keeps the card's
 *  buttons disabled until it settles (and for good once it resolves — the
 *  card goes when the request is resolved or withdrawn); a rejection shows
 *  inline with the buttons usable again, save a
 *  `PermissionAnswerRefusedError`, which the host has already told the person
 *  about. */
export type RequestResponder = (
  answer: RequestAnswer
) => void | Promise<unknown>

export interface RequestAnswerState {
  state: BlockingCardResponseState
  /** An answer is out, or went through: every control is disabled. */
  sending: boolean
  send: (answer: RequestAnswer) => void
}

/**
 * Answering one request from a card. Never optimistic: a resolved answer
 * leaves the card disabled until the store drops the request on
 * `request.resolved` / `request.withdrawn` — the same for an
 * `already_resolved` or `gone` outcome, which raises no error: someone else
 * answered, or the request went away, and the card just goes.
 */
export function useRequestAnswer(
  requestId: string | null,
  onRespond: RequestResponder
): RequestAnswerState {
  const response = useBlockingCardResponse(requestId)
  const { record } = response
  // Synchronous guard against a double click before `sending` re-renders.
  const inFlight = useRef<string | null>(null)
  const sending = response.state === "sending"
  const send = useCallback(
    (answer: RequestAnswer) => {
      if (!requestId || sending || inFlight.current === requestId) return
      const result = onRespond(answer)
      if (!isPromiseLike(result)) return
      inFlight.current = requestId
      record(requestId, "sending")
      // A refusal (an extension still deciding) was already explained in a
      // toast by the host, and the request is still open: the controls come
      // back without a second, vaguer error under them.
      result.then(undefined, (e: unknown) => {
        if (inFlight.current === requestId) inFlight.current = null
        record(
          requestId,
          e instanceof PermissionAnswerRefusedError ? "idle" : "failed"
        )
      })
    },
    [onRespond, record, requestId, sending]
  )
  return { state: response.state, sending, send }
}

/**
 * What is under an approval card's header. Some hosts clip what doesn't fit,
 * so it never takes more than this much of the page, and the options scroll
 * within their part of it: however long a label is, each of them can be
 * reached. What they are about gives way first.
 */
export const APPROVAL_BODY = "flex max-h-[60dvh] flex-col"
/** The padding, taken back by the margin, is room for a button's focus ring. */
export const APPROVAL_OPTIONS =
  "-m-1 flex max-h-[min(40dvh,20rem)] shrink-0 flex-wrap gap-2 overflow-y-auto p-1"

/** What a card shows of an approval: the agent's own words, in the user's
 *  language where the vocabulary knows them. */
export function useApprovalView(
  request: ApprovalRequest,
  agentType: AgentType | null | undefined
): ApprovalView {
  const vocabulary = useAgentVocabulary(agentType)
  return useMemo(() => {
    const view = approvalView(request)
    const labels = vocabulary.permissionOptions(vocabularyOptions(view.options))
    return {
      ...view,
      title: vocabulary.permissionTitle(view.title),
      options: view.options.map((option, index) => ({
        ...option,
        label: labels[index].name,
      })),
    }
  }, [request, vocabulary])
}

/** The transcript item a request is about, read live from the store. */
export function useRequestItem(
  conversationId: number | null | undefined,
  itemId: ItemId | undefined
): Item | null {
  return useConversationRuntimeStore((state) =>
    conversationId != null && itemId
      ? selectTranscriptItem(state, conversationId, itemId)
      : null
  )
}

interface PermissionDialogProps {
  /** An approval (any subject but `plan`, which has its own card) or an
   *  `unknown` request; `null` renders nothing. */
  request: AgentRequest | null
  /** The conversation it is open in — where the tool call an approval is
   *  about is read for the command, diff or arguments it shows. */
  conversationId?: number | null
  /** The tool call it is about, for a host that holds the call itself rather
   *  than a conversation to read it from (an assistant's mirror card). */
  item?: Item | null
  onRespond: RequestResponder
  /** Approvals waiting behind this one (only one shows at a time). */
  queued?: number
  /** Which agent asked, for saying its options in the user's language; without
   *  it they keep the words they came with. */
  agentType?: AgentType | null
}

export function PermissionDialog({
  request,
  conversationId,
  item: givenItem,
  onRespond,
  queued = 0,
  agentType,
}: PermissionDialogProps) {
  const requestId = request?.request_id ?? null
  const answer = useRequestAnswer(requestId, onRespond)
  const collapse = useBlockingCardCollapse(requestId, {
    locked: answer.sending,
  })
  const storedItem = useRequestItem(conversationId, request?.item_id)
  const item = givenItem ?? storedItem
  if (!request) return null
  if (request.type !== "approval") {
    return <UnknownRequestCard answer={answer} queued={queued} />
  }
  return (
    <ApprovalCard
      request={request}
      item={item}
      answer={answer}
      collapse={collapse}
      queued={queued}
      agentType={agentType}
    />
  )
}

function QueuedBadge({ queued }: { queued: number }) {
  const t = useTranslations("Folder.chat.permissionDialog")
  // Only one card shows at a time, so without this the remaining approvals
  // look like the agent has stopped responding.
  if (queued <= 0) return null
  return (
    <Badge variant="secondary" className="text-3xs tabular-nums">
      {t("queuedCount", { count: queued })}
    </Badge>
  )
}

function RespondFailed({ state }: { state: BlockingCardResponseState }) {
  const t = useTranslations("Folder.chat.permissionDialog")
  if (state !== "failed") return null
  return (
    <p role="alert" className="mt-2 text-xs text-destructive">
      {t("respondFailed")}
    </p>
  )
}

/** A request this build can't show: what it is isn't known, so all it offers
 *  is the decline every card has. */
function UnknownRequestCard({
  answer,
  queued,
}: {
  answer: RequestAnswerState
  queued: number
}) {
  const t = useTranslations("AgentRequests")
  return (
    <div
      role="group"
      aria-label={t("unknown.title")}
      data-decor-part="notice"
      className="mx-4 mb-3 rounded-xl border border-border/70 bg-card/95 p-3 shadow-sm"
    >
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0 space-y-1">
          <div className="flex items-center gap-1.5 text-sm font-medium">
            <ShieldQuestion className="h-4 w-4 shrink-0 text-amber-500" />
            <span className="truncate">{t("unknown.title")}</span>
          </div>
          <p className="text-xs text-muted-foreground">
            {t("unknown.description")}
          </p>
        </div>
        <QueuedBadge queued={queued} />
      </div>
      <div className="mt-3 flex flex-wrap gap-2">
        <Button
          variant="outline"
          disabled={answer.sending}
          onClick={() => answer.send(declineAnswer())}
        >
          {t("decline")}
        </Button>
      </div>
      <RespondFailed state={answer.state} />
    </div>
  )
}

function ApprovalCard({
  request,
  item,
  answer,
  collapse,
  queued,
  agentType,
}: {
  request: ApprovalRequest
  item: Item | null
  answer: RequestAnswerState
  collapse: ReturnType<typeof useBlockingCardCollapse>
  queued: number
  agentType?: AgentType | null
}) {
  const t = useTranslations("Folder.chat.permissionDialog")
  const tRequests = useTranslations("AgentRequests")
  const view = useApprovalView(request, agentType)
  const preview = useMemo(
    () => (view.subject === "tool" ? toolPreview(item) : null),
    [item, view.subject]
  )
  const offerDecline = !hasRejectOption(view)
  const isTool = view.subject === "tool"

  return (
    <div
      role="group"
      aria-label={view.title}
      data-decor-part="notice"
      className="mx-4 mb-3 rounded-xl border border-border/70 bg-card/95 p-3 shadow-sm"
    >
      <div
        className={
          collapse.collapsed
            ? "flex items-center justify-between gap-2"
            : "flex items-start justify-between gap-2"
        }
      >
        <div className="min-w-0 space-y-1">
          <div className="flex items-center gap-1.5 text-sm font-medium">
            <ShieldAlert className="h-4 w-4 shrink-0 text-amber-500" />
            <span className="truncate">{view.title}</span>
          </div>
          {!collapse.collapsed && isTool && (
            <p className="text-xs text-muted-foreground">{t("subtitle")}</p>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <QueuedBadge queued={queued} />
          {preview && (
            <Badge variant="outline" className="text-3xs">
              {preview.canonical === "other"
                ? preview.name || t("kindFallbackTool")
                : preview.canonical.replace(/_/g, " ")}
            </Badge>
          )}
          <BlockingCardCollapseButton collapse={collapse} />
        </div>
      </div>

      {/* Folded, the body and the options are hidden, not unmounted: the
          scroll position and an opened <details> are still there on opening.
          No option is offered on the folded line — a one-line strip is too
          easy to hit by accident. */}
      <div
        id={collapse.bodyId}
        hidden={collapse.collapsed}
        className={APPROVAL_BODY}
      >
        <div className="mt-3 max-h-[min(36vh,18rem)] space-y-2 overflow-y-auto pr-1">
          {view.detail && (
            <div className="rounded-md border border-border/60 bg-muted/20 p-2 text-xs text-foreground/90">
              <MessageResponse>{view.detail}</MessageResponse>
            </div>
          )}

          {view.path && (
            <div className="flex items-center gap-2 rounded-md border border-border/60 bg-muted/20 p-2 text-xs">
              <FolderOpen className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span
                className="break-all font-mono text-foreground/90"
                dir="ltr"
              >
                {view.path}
              </span>
            </div>
          )}

          {view.entries.length > 0 && (
            <ul className="space-y-1 rounded-md border border-border/60 bg-muted/20 p-2">
              {view.entries.map((entry, index) => (
                <li
                  key={`${entry}-${index}`}
                  className="flex items-start gap-2 text-xs"
                >
                  <ListChecks className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                  <span
                    className="break-all font-mono text-foreground/90"
                    dir="ltr"
                  >
                    {entry}
                  </span>
                </li>
              ))}
            </ul>
          )}

          {preview && <ToolPreviewBody preview={preview} />}
        </div>

        <div className={cn(APPROVAL_OPTIONS, "mt-2")}>
          {view.options.map((option) => (
            <Button
              key={option.optionId}
              variant={option.emphasized ? "default" : "outline"}
              className="h-auto min-h-9 max-w-full text-start wrap-anywhere whitespace-pre-wrap"
              title={option.description ?? undefined}
              disabled={answer.sending}
              onClick={() => answer.send(optionAnswer(option.optionId))}
            >
              {option.label}
            </Button>
          ))}
          {/* Every card can be declined: when the agent offers no rejection
              of its own, the card adds one. */}
          {offerDecline && (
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
        <RespondFailed state={answer.state} />
      </div>
    </div>
  )
}

/** The tool call the approval is about: its command, its diff, the page or
 *  search it reaches — else its arguments one by one. */
function ToolPreviewBody({ preview }: { preview: ToolPreview }) {
  const t = useTranslations("Folder.chat.permissionDialog")
  const tRequests = useTranslations("AgentRequests")
  return (
    <>
      {preview.command && (
        <div className="space-y-1.5 rounded-md border border-border/60 bg-muted/20 p-2">
          <div className="flex items-center gap-1 text-xs text-muted-foreground">
            <Terminal className="h-3.5 w-3.5" />
            <span>{t("command")}</span>
          </div>
          <CodeBlock code={preview.command} language="bash" />
          {preview.cwd && (
            <div className="break-all text-xs text-muted-foreground">
              {t("cwd", { cwd: preview.cwd })}
            </div>
          )}
        </div>
      )}

      {preview.diff && <UnifiedDiffPreview diffText={preview.diff} />}

      {/* What it changes with no diff to show — a delete or a move most of
          all — named with its operation, beside the diff of the rest. */}
      {preview.fileOps.length > 0 && (
        <ul
          className="space-y-1 rounded-md border border-border/60 bg-muted/20 p-2"
          data-file-ops
        >
          {preview.fileOps.map((change) => (
            <li
              key={`${change.op}:${change.path}`}
              className="flex items-start gap-2 text-xs"
              data-file-op={change.op}
            >
              {change.op === "delete" ? (
                <Trash2 className="mt-0.5 h-3.5 w-3.5 shrink-0 text-destructive" />
              ) : change.op === "move" ? (
                <ArrowRightLeft className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              ) : change.op === "add" ? (
                <FilePlus className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              ) : (
                <FileText className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              )}
              <span className="min-w-0 space-y-0.5">
                <span
                  className={
                    change.op === "delete"
                      ? "block font-medium text-destructive"
                      : "block font-medium text-foreground/90"
                  }
                >
                  {change.op === "move" && change.fromPath
                    ? tRequests("fileOp.moveFrom", { from: change.fromPath })
                    : tRequests(`fileOp.${change.op}`)}
                </span>
                <span
                  className="block break-all font-mono text-foreground/90"
                  dir="ltr"
                >
                  {change.path}
                </span>
              </span>
            </li>
          ))}
        </ul>
      )}

      {preview.paths.length > 0 && (
        <div className="space-y-1 rounded-md border border-border/60 bg-muted/20 p-2">
          {preview.paths.map((path) => (
            <div key={path} className="flex items-center gap-2 text-xs">
              <FileText className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span
                className="break-all font-mono text-foreground/90"
                dir="ltr"
              >
                {path}
              </span>
            </div>
          ))}
        </div>
      )}

      {(preview.url || preview.query) && (
        <div className="space-y-1.5 rounded-md border border-border/60 bg-muted/20 p-2">
          {preview.url && (
            <div className="flex items-center gap-2 text-xs">
              <Globe className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span className="break-all font-mono text-foreground/90">
                {preview.url}
              </span>
            </div>
          )}
          {preview.query && (
            <div className="flex items-center gap-2 text-xs">
              <Search className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span className="break-all text-foreground/90">
                {preview.query}
              </span>
            </div>
          )}
        </div>
      )}

      {/* Nothing above applies (an MCP tool's call, say): its parameters one
          by one, a long text with its line breaks — not the whole call as
          escaped JSON, which stays one click away below. */}
      {preview.inputFields.length > 0 && (
        <div className="space-y-1.5 rounded-md border border-border/60 bg-muted/20 p-2 text-xs">
          <dl className="space-y-1.5">
            {preview.inputFields.map((field) => (
              <div
                key={JSON.stringify(field.path)}
                className={
                  field.multiline ? "space-y-0.5" : "flex items-start gap-2"
                }
              >
                <dt
                  className="shrink-0 font-mono text-muted-foreground"
                  dir="ltr"
                >
                  {field.path.map((name, index) => (
                    <span key={index}>
                      {index > 0 && (
                        <span aria-hidden className="px-0.5 opacity-60">
                          ›
                        </span>
                      )}
                      {name}
                    </span>
                  ))}
                </dt>
                <dd
                  className={
                    field.multiline
                      ? "whitespace-pre-wrap break-words rounded bg-muted/40 p-1.5 text-foreground/90"
                      : "min-w-0 whitespace-pre-wrap break-words text-foreground/90"
                  }
                >
                  {field.value}
                </dd>
              </div>
            ))}
          </dl>
          {preview.json && (
            <details>
              <summary className="cursor-pointer text-muted-foreground">
                JSON
              </summary>
              <pre className="mt-1 whitespace-pre-wrap break-all text-foreground/90">
                {preview.json}
              </pre>
            </details>
          )}
        </div>
      )}

      {preview.inputFields.length === 0 && preview.json && (
        <pre className="rounded-md border border-border/60 bg-muted/20 p-2 text-xs whitespace-pre-wrap break-all text-foreground/90">
          {preview.json}
        </pre>
      )}
    </>
  )
}
