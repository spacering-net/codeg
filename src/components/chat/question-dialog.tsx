"use client"

import { useState, useRef, useEffect, useCallback } from "react"
import { useTranslations } from "next-intl"
import { MessageCircleQuestion, SendHorizonal } from "lucide-react"
import { Button } from "@/components/ui/button"
import {
  BlockingCardCollapseButton,
  firstNonEmptyLine,
  useBlockingCardCollapse,
} from "@/components/chat/blocking-card-collapse"
import {
  useRequestAnswer,
  type RequestResponder,
} from "@/components/chat/permission-dialog"
import { matchShortcutEvent } from "@/lib/keyboard-shortcuts"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { useImeGuard } from "@/hooks/use-ime-guard"
import {
  declineAnswer,
  freeTextAnswer,
  type QuestionRequest,
} from "@/lib/permission-request"
import { cn } from "@/lib/utils"

interface QuestionDialogProps {
  /**
   * An open question request asking one free-text question (see
   * `isFreeTextQuestion`); `null` renders nothing. A multiple-choice set
   * renders as `QuestionRequestCard` instead.
   */
  request: QuestionRequest | null
  /**
   * Send the answer. While the returned promise is out the answer stays in
   * the box and the card is locked; once it resolves the card stays locked
   * until the request is resolved or withdrawn and the card goes; a rejection
   * shows inline with the box editable again.
   */
  onRespond: RequestResponder
}

export function QuestionDialog({ request, onRespond }: QuestionDialogProps) {
  const t = useTranslations("Folder.chat.questionDialog")
  const tAsk = useTranslations("Folder.chat.askQuestion")
  const ime = useImeGuard()
  const { shortcuts } = useShortcutSettings()
  const [answer, setAnswer] = useState("")
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const prevRequestIdRef = useRef<string | null>(null)

  const requestId = request?.request_id ?? null
  if (requestId !== prevRequestIdRef.current) {
    prevRequestIdRef.current = requestId
    if (requestId && answer !== "") {
      setAnswer("")
    }
  }
  const response = useRequestAnswer(requestId, onRespond)
  const { sending, send } = response
  const collapse = useBlockingCardCollapse(requestId, { locked: sending })

  useEffect(() => {
    if (requestId) {
      textareaRef.current?.focus()
    }
  }, [requestId])

  const handleSubmit = useCallback(() => {
    const trimmed = answer.trim()
    if (!request || !trimmed || sending) return
    send(freeTextAnswer(request, trimmed))
  }, [answer, request, send, sending])

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      // The Enter that confirms a CJK candidate must reach the IME, not send.
      if (ime.isComposing(e)) return
      if (matchShortcutEvent(e, shortcuts.send_message)) {
        e.preventDefault()
        handleSubmit()
      }
    },
    [ime, handleSubmit, shortcuts]
  )

  if (!request) return null
  const question = request.questions[0]?.question ?? ""
  const firstLine = firstNonEmptyLine(question)

  return (
    <div
      role="group"
      aria-label={t("title")}
      data-decor-part="notice"
      className="mx-4 mb-3 rounded-xl border border-blue-500/30 bg-card/95 p-3 shadow-sm"
    >
      <div className="flex items-center gap-1.5 text-sm font-medium">
        <MessageCircleQuestion className="h-4 w-4 shrink-0 text-blue-500" />
        <span className="shrink-0">{t("title")}</span>
        {collapse.collapsed && firstLine ? (
          <span className="min-w-0 truncate font-normal text-muted-foreground">
            <span aria-hidden> · </span>
            {firstLine}
          </span>
        ) : null}
        <BlockingCardCollapseButton collapse={collapse} className="ms-auto" />
      </div>

      {/* Folded, hidden rather than unmounted: what is typed stays. */}
      <div id={collapse.bodyId} hidden={collapse.collapsed}>
        <p className="mt-2 text-sm text-foreground/90 whitespace-pre-wrap">
          {question}
        </p>

        <div className="mt-3 flex gap-2">
          <textarea
            ref={textareaRef}
            value={answer}
            onChange={(e) => setAnswer(e.target.value)}
            {...ime.props}
            onKeyDown={handleKeyDown}
            placeholder={t("placeholder")}
            rows={2}
            readOnly={sending}
            className={cn(
              "flex-1 resize-none rounded-md border border-border bg-background px-3 py-2 text-sm placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring",
              sending && "opacity-70"
            )}
          />
          <div className="flex flex-col justify-end gap-1.5">
            {/* Every card can be declined. */}
            <Button
              variant="ghost"
              size="sm"
              disabled={sending}
              onClick={() => send(declineAnswer())}
            >
              {tAsk("skip")}
            </Button>
            <Button
              size="sm"
              disabled={!answer.trim() || sending}
              onClick={handleSubmit}
            >
              <SendHorizonal className="mr-1.5 h-3.5 w-3.5" />
              {t("send")}
            </Button>
          </div>
        </div>
        {response.state === "failed" && (
          <p role="alert" className="mt-2 text-xs text-destructive">
            {t("sendFailed")}
          </p>
        )}
      </div>
    </div>
  )
}
