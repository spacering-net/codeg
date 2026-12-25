"use client"

/**
 * After a move to an account that can't read the conversation's history: what
 * happened, and "Start a new session here" (`start_fresh`), which works while
 * the turn that failed is still the conversation's last one.
 */

import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"
import { create } from "zustand"

import { useAccountName, useMoveWords } from "@/components/chat/move-accounts"
import { useTurnAgent } from "@/components/message/turn-agent-context"
import { Button } from "@/components/ui/button"
import type { AdaptedNoticePart } from "@/lib/adapters/ai-elements-adapter"
import { parseMoveError } from "@/lib/agent-contract"
import { switchConversationInstance } from "@/lib/api/conversation-move"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

/** The sentence of a `history_unreadable` notice. */
export function HistoryUnreadableText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("UsageLimitRelay.historyUnreadable")
  const nameOf = useAccountName()
  const { instance, fresh_ready } = part.params ?? {}
  if (!instance) return <>{part.text}</>
  const account = nameOf(instance)
  return (
    <>
      {fresh_ready === "true"
        ? t("freshReady", { account })
        : t("text", { account })}
    </>
  )
}

/** What became of one notice's button. Outlives the notice's row: the list
 *  unmounts it when it scrolls away. */
type StartState =
  | { step: "starting" }
  | { step: "failed"; message: string }
  /** The new session waits for the next message. */
  | { step: "ready" }
  /** The conversation has gone on since. */
  | { step: "gone" }

const useStartFreshStore = create<{ starts: Record<string, StartState> }>(
  () => ({ starts: {} })
)

/** Every button as new (another backend, or a test). */
export function resetStartFresh(): void {
  useStartFreshStore.setState({ starts: {} })
}

registerBackendScopedStoreReset(resetStartFresh)

/** "Start a new session here", under the notice that offers it; nothing where
 *  the conversation or the turn isn't known, or a new session is set up. */
export function StartFreshAction({ part }: { part: AdaptedNoticePart }) {
  const { conversationId } = useTurnAgent()
  const { instance, turn_id: turnId, attempt } = part.params ?? {}
  const attemptNumber = Number(attempt)
  if (
    conversationId === null ||
    !instance ||
    !turnId ||
    !Number.isInteger(attemptNumber)
  ) {
    return null
  }
  return (
    <StartFreshButton
      conversationId={conversationId}
      instance={instance}
      turnId={turnId}
      attempt={attemptNumber}
    />
  )
}

function StartFreshButton({
  conversationId,
  instance,
  turnId,
  attempt,
}: {
  conversationId: number
  instance: string
  turnId: string
  attempt: number
}) {
  const t = useTranslations("UsageLimitRelay.historyUnreadable")
  const words = useMoveWords()
  const key = `${conversationId}:${turnId}:${attempt}`
  const state = useStartFreshStore((store) => store.starts[key])
  const setState = (next: StartState) =>
    useStartFreshStore.setState((store) => ({
      starts: { ...store.starts, [key]: next },
    }))

  const start = async () => {
    const current = useStartFreshStore.getState().starts[key]
    if (current && current.step !== "failed") return
    setState({ step: "starting" })
    try {
      await switchConversationInstance({
        conversation_id: conversationId,
        instance_id: instance,
        action: { type: "start_fresh", turn_id: turnId, attempt },
      })
      setState({ step: "ready" })
    } catch (error) {
      setState(
        parseMoveError(error)?.type === "stale"
          ? { step: "gone" }
          : { step: "failed", message: words.error(error) }
      )
    }
  }

  if (state?.step === "ready" || state?.step === "gone") {
    return <p role="status">{t(state.step)}</p>
  }
  const starting = state?.step === "starting"
  return (
    <div className="space-y-1 pt-1">
      <Button
        size="sm"
        variant="outline"
        className="h-auto min-h-7 whitespace-normal text-start"
        disabled={starting}
        onClick={() => void start()}
      >
        {starting ? <Loader2 className="size-3.5 animate-spin" /> : null}
        {starting ? t("starting") : t("startFresh")}
      </Button>
      {state?.step === "failed" ? (
        <p role="alert" className="text-destructive">
          {state.message}
        </p>
      ) : null}
    </div>
  )
}
