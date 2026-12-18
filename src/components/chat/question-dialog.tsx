"use client"

import { useState, useRef, useEffect, useCallback } from "react"
import { useTranslations } from "next-intl"
import { MessageCircleQuestion, SendHorizonal } from "lucide-react"
import { Button } from "@/components/ui/button"
import {
  BlockingCardCollapseButton,
  isPromiseLike,
  useBlockingCardCollapse,
} from "@/components/chat/blocking-card-collapse"
import { matchShortcutEvent } from "@/lib/keyboard-shortcuts"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { cn } from "@/lib/utils"
import type { PendingQuestion } from "@/contexts/acp-connections-context"

interface QuestionDialogProps {
  question: PendingQuestion | null
  /**
   * Send the answer. A host that returns a promise gets the in-flight state:
   * the answer stays in the box until the promise settles — cleared once it
   * resolves, kept with an inline error when it rejects. A host that returns
   * nothing keeps the card as it was: the box empties at once.
   */
  onAnswer: (answer: string) => void | Promise<void>
}

export function QuestionDialog({ question, onAnswer }: QuestionDialogProps) {
  const t = useTranslations("Folder.chat.questionDialog")
  const ime = useImeGuard()
  const { shortcuts } = useShortcutSettings()
  const [answer, setAnswer] = useState("")
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const prevQuestionIdRef = useRef<string | null>(null)

  const questionId = question?.tool_call_id ?? null
  // The answer on its way, and how the last one went — both for the question
  // they were sent for only (see the settlement in `handleSubmit`).
  const [submit, setSubmit] = useState<{
    questionId: string | null
    state: "idle" | "sending" | "failed"
  }>({ questionId, state: "idle" })
  if (questionId !== prevQuestionIdRef.current) {
    prevQuestionIdRef.current = questionId
    if (questionId && answer !== "") {
      setAnswer("")
    }
  }
  if (submit.questionId !== questionId) {
    setSubmit({ questionId, state: "idle" })
  }
  const submitState = submit.questionId === questionId ? submit.state : "idle"
  const sending = submitState === "sending"
  const collapse = useBlockingCardCollapse(questionId, { locked: sending })

  // The question on the card now, read by a settlement that comes back later.
  const currentIdRef = useRef(questionId)
  useEffect(() => {
    currentIdRef.current = questionId
  }, [questionId])

  useEffect(() => {
    if (question) {
      textareaRef.current?.focus()
    }
  }, [question])

  const handleSubmit = useCallback(() => {
    const trimmed = answer.trim()
    if (!trimmed || sending) return
    const id = questionId
    const result = onAnswer(trimmed)
    if (!isPromiseLike(result)) {
      setAnswer("")
      return
    }
    setSubmit({ questionId: id, state: "sending" })
    // A settlement for a question no longer on the card is dropped: the new
    // one's answer, lock and error are its own.
    result.then(
      () => {
        if (currentIdRef.current !== id) return
        setAnswer("")
        setSubmit({ questionId: id, state: "idle" })
      },
      () => {
        if (currentIdRef.current !== id) return
        setSubmit({ questionId: id, state: "failed" })
      }
    )
  }, [answer, onAnswer, questionId, sending])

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

  if (!question) return null

  const firstLine =
    question.question
      .split("\n")
      .map((line) => line.trim())
      .find((line) => line.length > 0) ?? ""

  return (
    <div
      role="group"
      aria-label={t("title")}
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
          {question.question}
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
          <Button
            size="sm"
            disabled={!answer.trim() || sending}
            onClick={handleSubmit}
            className="self-end"
          >
            <SendHorizonal className="mr-1.5 h-3.5 w-3.5" />
            {t("send")}
          </Button>
        </div>
        {submitState === "failed" && (
          <p role="alert" className="mt-2 text-xs text-destructive">
            {t("sendFailed")}
          </p>
        )}
      </div>
    </div>
  )
}
