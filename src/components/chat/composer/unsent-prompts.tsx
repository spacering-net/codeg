"use client"

import { useCallback, useEffect } from "react"
import { useTranslations } from "next-intl"
import { CircleAlert, X } from "lucide-react"

import { Button } from "@/components/ui/button"
import { extractAppCommandError } from "@/lib/app-error"
import type { PromptDraft } from "@/lib/types"
import {
  useConversationRuntimeActions,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  addUnsentPrompt,
  deliveryOfFailedSend,
  latestTurnOf,
  noteSentPrompt,
  removeUnsentPrompt,
  selectSent,
  selectUnsent,
  sentPromptVerdict,
  settleSentPrompt,
  transcriptHoldsPrompt,
  useUnsentPromptsStore,
  type UnsentPrompt,
} from "@/stores/unsent-prompts-store"

/** The conversation's row and the runtime session showing it: they differ
 *  for one that started as a draft here. */
interface PromptTracking {
  conversationId: number
  runtimeConversationId: number
}

/**
 * Watches one message a surface is sending. Its send options, to pass along:
 * a message whose call fails joins the "not sent" list, one that went out is
 * watched until the transcript holds it (`useUnsentPrompts`).
 */
export function trackPromptSend(
  { conversationId, runtimeConversationId }: PromptTracking,
  message: { opId: string; draft: PromptDraft; modeId: string | null }
): {
  onDispatch: () => void
  /** The send failed for good. (One settled another way — queued, handed
   *  back — takes its optimistic turn along, which ends the watch.) */
  failed: (error: unknown) => void
} {
  let dispatched = false
  return {
    onDispatch: () => {
      dispatched = true
      noteSentPrompt(conversationId, {
        ...message,
        afterTurn: latestTurnOf(
          useConversationRuntimeStore
            .getState()
            .byConversationId.get(runtimeConversationId)
        ),
      })
    },
    failed: (error) => {
      const appError = extractAppCommandError(error)
      addUnsentPrompt(conversationId, {
        ...message,
        delivery: deliveryOfFailedSend(error, dispatched),
        reason:
          appError?.message ?? (error instanceof Error ? error.message : null),
      })
    },
  }
}

/**
 * The conversation's messages that didn't reach the agent. While one sent
 * from here is still on its way it is watched in the transcript, and listed
 * once the turn it started failed without it; one that turns up after all
 * leaves the list.
 */
export function useUnsentPrompts(
  conversationId: number | null,
  runtimeConversationId: number
): readonly UnsentPrompt[] {
  const { removeOptimisticTurn } = useConversationRuntimeActions()
  const unsent = useUnsentPromptsStore((s) => selectUnsent(s, conversationId))
  const sent = useUnsentPromptsStore((s) => selectSent(s, conversationId))
  // Only what changes the lists, as text: a streamed reply re-renders nothing.
  const news = useConversationRuntimeStore((s) => {
    if (sent.length === 0 && unsent.length === 0) return ""
    const session = s.byConversationId.get(runtimeConversationId)
    return [
      ...sent
        .filter((prompt) => sentPromptVerdict(session, prompt) !== "waiting")
        .map((prompt) => prompt.opId),
      ...unsent
        .filter((prompt) => transcriptHoldsPrompt(session, prompt.opId))
        .map((prompt) => prompt.opId),
    ].join(" ")
  })
  useEffect(() => {
    if (conversationId === null || news === "") return
    const session = useConversationRuntimeStore
      .getState()
      .byConversationId.get(runtimeConversationId)
    for (const prompt of sent) {
      const verdict = sentPromptVerdict(session, prompt)
      if (verdict === "waiting") continue
      if (verdict === "settled") {
        settleSentPrompt(conversationId, prompt.opId)
        continue
      }
      addUnsentPrompt(conversationId, {
        opId: prompt.opId,
        draft: prompt.draft,
        modeId: prompt.modeId,
        delivery: "unconfirmed",
        reason: verdict.reason,
      })
      // The list has it now; in the conversation it would read as sent.
      removeOptimisticTurn(runtimeConversationId, prompt.opId)
    }
    for (const prompt of unsent) {
      if (transcriptHoldsPrompt(session, prompt.opId)) {
        removeUnsentPrompt(conversationId, prompt.opId)
      }
    }
  }, [
    conversationId,
    news,
    removeOptimisticTurn,
    runtimeConversationId,
    sent,
    unsent,
  ])
  return unsent
}

/**
 * The messages that didn't go through, over the composer: each with "Send
 * again" and a way to drop it. Nothing is sent without that button.
 */
export function UnsentPromptList({
  conversationId,
  prompts,
  canSend,
  onSend,
}: {
  conversationId: number
  prompts: readonly UnsentPrompt[]
  /** The agent can take a message now. */
  canSend: boolean
  onSend: (draft: PromptDraft, modeId: string | null) => void
}) {
  const t = useTranslations("Folder.chat.composerNotices")
  const sendAgain = useCallback(
    (prompt: UnsentPrompt) => {
      // Off the list first: sent under a new id, it is listed again if that
      // fails too.
      removeUnsentPrompt(conversationId, prompt.opId)
      onSend(prompt.draft, prompt.modeId)
    },
    [conversationId, onSend]
  )
  if (prompts.length === 0) return null
  return (
    <ul
      aria-label={t("notSentList")}
      data-slot="unsent-prompts"
      className="mb-1.5 flex flex-col gap-1.5"
    >
      {prompts.map((prompt) => (
        <li
          key={prompt.opId}
          data-delivery={prompt.delivery}
          className="flex min-w-0 flex-wrap items-start gap-x-2 gap-y-1 rounded-2xl border border-destructive/30 bg-destructive/5 px-3 py-1.5 text-xs"
        >
          <CircleAlert
            className="mt-0.5 size-3.5 shrink-0 text-destructive"
            aria-hidden
          />
          <div className="min-w-0 flex-1 basis-40">
            <p role="status" className="break-words font-medium">
              {prompt.delivery === "not_sent"
                ? t("notSent")
                : t("maybeNotArrived")}
            </p>
            <p className="line-clamp-2 break-words whitespace-pre-wrap text-muted-foreground">
              {prompt.draft.displayText}
            </p>
            {prompt.reason ? (
              <p
                className="line-clamp-2 break-words text-muted-foreground"
                title={prompt.reason}
              >
                {prompt.reason}
              </p>
            ) : null}
          </div>
          <div className="ms-auto flex shrink-0 items-center gap-1">
            <Button
              type="button"
              variant="outline"
              size="xs"
              disabled={!canSend}
              title={canSend ? undefined : t("sendAgainLater")}
              onClick={() => sendAgain(prompt)}
            >
              {t("sendAgain")}
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              aria-label={t("dismiss")}
              title={t("dismiss")}
              onClick={() => removeUnsentPrompt(conversationId, prompt.opId)}
            >
              <X />
            </Button>
          </div>
        </li>
      ))}
    </ul>
  )
}
