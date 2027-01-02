"use client"

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef } from "react"
import { useTranslations } from "next-intl"
import { CircleAlert, X } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  isUnsettled,
  type UseMessageQueueReturn,
} from "@/hooks/use-message-queue"
import type { PromptSendWatch } from "@/lib/api"
import { extractAppCommandError } from "@/lib/app-error"
import { fitToAgent, useSkillsToFit } from "@/lib/prompt-agent"
import { whyNotSwitched } from "@/lib/source-error"
import type { PromptDraft, PromptHandle, PromptInputBlock } from "@/lib/types"
import {
  isOnRecord,
  sentBefore,
  type PromptOwner,
  type SentBefore,
} from "@/lib/waiting-prompts"
import {
  getRuntimeSession,
  useConversationRuntimeActions,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { useConversationSourceStore } from "@/stores/conversation-source-store"
import {
  addUnsentPrompt,
  adoptLeftPrompts,
  askAboutPrompt,
  askAnew,
  deliveryOfFailedSend,
  deliveryOnRecord,
  historyShowsPrompt,
  lastMessageOf,
  latestTurnOf,
  noteSentPrompt,
  removeUnsentPrompt,
  selectSent,
  selectUnsent,
  sentPromptVerdict,
  settleSentPrompt,
  transcriptHoldsPrompt,
  updateSentPrompt,
  useUnsentPromptsStore,
  type UnsentPrompt,
} from "@/stores/unsent-prompts-store"

/** Who the message waits for (its conversation, or the draft tab until there
 *  is one), and the runtime session showing it: that one keeps its id when a
 *  draft becomes a conversation. */
interface PromptTracking {
  owner: PromptOwner
  runtimeConversationId: number
}

/** A message a surface is sending. */
export interface TrackedPrompt {
  /** To pass along with the send. */
  onDispatch: () => void
  /** To pass along with the send. */
  watch: PromptSendWatch
  /** The send failed for good. */
  failed: (error: unknown) => void
  /** The backend took the message. */
  admitted: () => void
  /** It wasn't sent for now: back into the queue, under its id and ahead of
   *  what was written since. `draft` is what the row shows, which for a held
   *  prompt is its display copy. */
  requeued: (
    requeueFront: UseMessageQueueReturn["requeueFront"],
    draft: PromptDraft,
    promptHandle?: PromptHandle | null
  ) => void
  /** The sender dealt with it another way: gave it back, say. */
  settled: () => void
  /** How it is sent again, if it went out to a backend that knows it. */
  before: () => SentBefore | undefined
}

/**
 * Watches one message a surface is sending, from now on: whatever becomes of
 * this page, the message is stored. One whose call fails joins the "not sent"
 * list, one that went out is watched until its turn went well
 * (`useUnsentPrompts`).
 */
export function trackPromptSend(
  { owner, runtimeConversationId }: PromptTracking,
  message: {
    opId: string
    draft: PromptDraft
    modeId: string | null
    /** Sent by its handle; `draft` is only its display copy. */
    held?: boolean
    /** When it went the first time, for one that is sent again. */
    sentAt?: number
    /** See `SentPrompt.unstored`. */
    unstored?: boolean
  }
): TrackedPrompt {
  const { unstored, ...prompt } = message
  const { opId } = prompt
  const sending = new AbortController()
  let dispatched = false
  let sentAt = prompt.sentAt
  const before = () => (sentAt === undefined ? undefined : { opId, sentAt })
  const note = (starting: boolean) => {
    const session = getRuntimeSession(runtimeConversationId)
    noteSentPrompt(owner, {
      ...prompt,
      sentAt,
      starting,
      unstored,
      connectionId: session?.transcript?.connectionId ?? null,
      afterMessage: lastMessageOf(session),
      afterTurn: latestTurnOf(session),
      sending,
    })
  }
  note(true)
  return {
    onDispatch: () => {
      dispatched = true
      sentAt ??= Date.now()
      note(false)
    },
    watch: {
      signal: sending.signal,
      isOver: () =>
        !selectSent(useUnsentPromptsStore.getState(), owner).some(
          (sent) => sent.sending === sending
        ),
      onSilence: (silent) => updateSentPrompt(owner, opId, { silent }),
      onNoRecord: () => {
        sentAt = undefined
        updateSentPrompt(owner, opId, { sentAt })
      },
    },
    failed: (error) => {
      // Sent again without getting that far, it may still have gone before.
      const delivery =
        !dispatched && sentAt !== undefined
          ? "unconfirmed"
          : deliveryOfFailedSend(error, dispatched)
      const appError = extractAppCommandError(error)
      const reason =
        whyNotSwitched(error) ??
        appError?.message ??
        (error instanceof Error ? error.message : null)
      addUnsentPrompt(owner, {
        ...prompt,
        sentAt,
        delivery,
        // How the link failed says nothing of the message, which is asked
        // about.
        reason: delivery === "not_sent" || sentAt === undefined ? reason : null,
      })
    },
    admitted: () => updateSentPrompt(owner, opId, { admitted: true }),
    requeued: (requeueFront, queued, promptHandle) => {
      requeueFront(queued, prompt.modeId, { promptHandle, sent: before() })
      settleSentPrompt(owner, opId)
    },
    settled: () => settleSentPrompt(owner, opId),
    before,
  }
}

/** The backend takes a message the agent refused off its record a moment
 *  after the turn's end. */
const RECORD_SETTLED_MS = 1_000

/** The messages `settleByRecord` is at. */
const settling = new Set<string>()

/**
 * Settles a sent message the transcript leaves open (`sentPromptVerdict`) by
 * what the backend has on record: off the conversation and on the list when
 * the agent never got it, or when nobody can say.
 */
async function settleByRecord(
  owner: PromptOwner,
  runtimeConversationId: number,
  opId: string,
  turnFailed: boolean
): Promise<void> {
  const { retractPrompt, settleLeftOutPrompt } =
    useConversationRuntimeStore.getState().actions
  if (settling.has(opId)) return
  settling.add(opId)
  try {
    if (turnFailed) {
      await new Promise((resolve) => setTimeout(resolve, RECORD_SETTLED_MS))
    }
    const known = await deliveryOnRecord(opId)
    const prompt = selectSent(useUnsentPromptsStore.getState(), owner).find(
      (sent) => sent.opId === opId
    )
    // The message the user is asked about stays where it is.
    if (!prompt || isUnsettled(owner)) return
    const session = getRuntimeSession(runtimeConversationId)
    const verdict = sentPromptVerdict(session, prompt)
    if (known !== "not_sent" && verdict === "waiting") return
    const shown = transcriptHoldsPrompt(session, opId)
    if (known === "sent") {
      // Until the conversation shows it.
      if (verdict === "moved") return
      settleSentPrompt(owner, opId)
      // It is there a second time, under no id of ours.
      if (verdict === "recorded") retractPrompt(runtimeConversationId, opId)
      // It stays on screen, and nothing waits for it any more.
      else if (verdict !== "settled" && !shown) {
        settleLeftOutPrompt(runtimeConversationId, opId)
      }
      return
    }
    if (known === "unknown" && (shown || verdict === "settled")) {
      settleSentPrompt(owner, opId)
      return
    }
    // The backend couldn't be asked, but the conversation has it.
    if (known === "unconfirmed" && (shown || verdict === "settled")) return
    addUnsentPrompt(owner, {
      opId,
      draft: prompt.draft,
      modeId: prompt.modeId,
      held: prompt.held,
      sentAt: prompt.sentAt,
      delivery: known,
      reason: typeof verdict === "object" ? verdict.reason : null,
    })
    // The list has it now; in the conversation it would read as sent.
    retractPrompt(runtimeConversationId, opId)
  } finally {
    settling.delete(opId)
  }
}

/** Whether the list waits for the backend's word on `prompt`. */
function isAskedAbout(prompt: UnsentPrompt): boolean {
  return prompt.delivery === "unconfirmed" && isOnRecord(prompt)
}

/**
 * The messages of a conversation (or of a draft tab) that didn't reach the
 * agent, those left by a window that was closed or a page that was reloaded
 * among them. While one sent from here is still on its way it is watched in
 * the transcript, and listed once the turn it started failed without it; one
 * that turns up after all leaves the list. The backend is asked about each
 * that may have arrived.
 */
export function useUnsentPrompts(
  owner: PromptOwner | null,
  runtimeConversationId: number
): readonly UnsentPrompt[] {
  const { removeOptimisticTurn, retractPrompt } =
    useConversationRuntimeActions()
  const unsent = useUnsentPromptsStore((s) => selectUnsent(s, owner))
  const sent = useUnsentPromptsStore((s) => selectSent(s, owner))
  useSkillsToFit(owner, unsent)
  useEffect(() => {
    if (owner !== null) void adoptLeftPrompts(owner)
  }, [owner])
  const unsettled = useIsUnsettled(owner)
  const askedFor = useRef<PromptOwner | null>(null)
  // Once as the conversation opens, and when a move to another agent is
  // settled; before the list is painted with what is about to change.
  useLayoutEffect(() => {
    if (owner !== null && !unsettled && askedFor.current !== owner) {
      askAnew(owner)
    }
    askedFor.current = unsettled ? null : owner
  }, [owner, unsettled])
  // Only what changes the lists, as text: a streamed reply re-renders nothing.
  const verdicts = useConversationRuntimeStore((s) => {
    if (sent.length === 0) return ""
    const session = s.byConversationId.get(runtimeConversationId)
    return sent
      .flatMap((prompt) => {
        const verdict = sentPromptVerdict(session, prompt)
        if (verdict === "waiting") return []
        return [prompt.opId, typeof verdict === "string" ? verdict : "failed"]
      })
      .join(" ")
  })
  const inTranscript = useConversationRuntimeStore((s) => {
    if (unsent.length === 0) return ""
    const session = s.byConversationId.get(runtimeConversationId)
    return unsent
      .filter(
        (prompt) =>
          transcriptHoldsPrompt(session, prompt.opId) ||
          historyShowsPrompt(session, prompt)
      )
      .map((prompt) => prompt.opId)
      .join(" ")
  })
  const arrived = useMemo(
    () => new Set(inTranscript.split(" ")),
    [inTranscript]
  )
  useEffect(() => {
    if (owner === null || verdicts === "") return
    const session = getRuntimeSession(runtimeConversationId)
    for (const prompt of sent) {
      const { opId } = prompt
      const verdict = sentPromptVerdict(session, prompt)
      if (verdict === "waiting") continue
      if (verdict === "settled") {
        settleSentPrompt(owner, opId)
        continue
      }
      if (isOnRecord(prompt)) {
        if (unsettled) continue
        void settleByRecord(
          owner,
          runtimeConversationId,
          opId,
          typeof verdict === "object"
        )
        continue
      }
      addUnsentPrompt(owner, {
        opId,
        draft: prompt.draft,
        modeId: prompt.modeId,
        delivery: "unconfirmed",
        reason: typeof verdict === "object" ? verdict.reason : null,
        held: prompt.held,
      })
      // The list has it now; in the conversation it would read as sent.
      removeOptimisticTurn(runtimeConversationId, opId)
    }
  }, [
    owner,
    removeOptimisticTurn,
    runtimeConversationId,
    sent,
    unsettled,
    verdicts,
  ])
  useEffect(() => {
    if (owner === null) return
    for (const prompt of unsent) {
      const { opId } = prompt
      if (!arrived.has(opId) && !isAskedAbout(prompt)) continue
      if (!isOnRecord(prompt) || prompt.delivery === "unknown") {
        removeUnsentPrompt(owner, opId)
        continue
      }
      // The transcript also has one that the agent refused.
      void askAboutPrompt(owner, opId).then((known) => {
        if (known === "not_sent") retractPrompt(runtimeConversationId, opId)
        // Its tab closed before the answer, and another view shows it.
        else if (known && known !== "sent") {
          removeOptimisticTurn(runtimeConversationId, opId)
        }
      })
    }
  }, [
    arrived,
    owner,
    removeOptimisticTurn,
    retractPrompt,
    runtimeConversationId,
    unsent,
  ])
  // One that the conversation shows isn't listed as well before the answer.
  return useMemo(
    () => unsent.filter((p) => !arrived.has(p.opId) || !isAskedAbout(p)),
    [arrived, unsent]
  )
}

function useIsUnsettled(owner: PromptOwner | null): boolean {
  return useConversationSourceStore(() => isUnsettled(owner))
}

/**
 * The messages that didn't go through, over the composer: each with "Send
 * again" and a way to drop it. Nothing is sent without that button. One that
 * isn't whole any more (its text kept by the backend, an attachment lost) can
 * be put back into the composer instead, and so can one that waited behind a
 * turn that is offered to go on with (`cut-off-turn.tsx`): one button goes on,
 * and it is that one. Before that, a line while the server
 * doesn't answer for a message that is still on its way.
 */
export function UnsentPromptList({
  owner,
  prompts,
  canSend,
  behindCutOff = false,
  onSend,
  onPutBack,
}: {
  owner: PromptOwner
  prompts: readonly UnsentPrompt[]
  /** The agent can take a message now. */
  canSend: boolean
  /** "Continue" is offered for the turn before them. */
  behindCutOff?: boolean
  /** `before`: how it is sent again without going out twice. `false` when it
   *  wasn't taken, and stays listed. */
  onSend: (
    draft: PromptDraft,
    modeId: string | null,
    before: SentBefore | undefined
  ) => unknown
  onPutBack: (blocks: PromptInputBlock[]) => void
}) {
  const t = useTranslations("Folder.chat.composerNotices")
  const silent = useUnsentPromptsStore((s) =>
    selectSent(s, owner).some((prompt) => prompt.silent && !prompt.admitted)
  )
  const unsettled = useIsUnsettled(owner)
  const sendAgain = useCallback(
    (prompt: UnsentPrompt) => {
      const { draft, modeId } = fitToAgent(owner, prompt)
      const taken = onSend(draft, modeId, sentBefore(prompt))
      if (taken !== false) removeUnsentPrompt(owner, prompt.opId)
    },
    [onSend, owner]
  )
  const putBack = useCallback(
    (prompt: UnsentPrompt) => {
      removeUnsentPrompt(owner, prompt.opId)
      onPutBack(fitToAgent(owner, prompt).draft.blocks)
    },
    [onPutBack, owner]
  )
  const listed = prompts.filter(
    (prompt) =>
      !isOnRecord(prompt) ||
      prompt.delivery === "not_sent" ||
      !(prompt.asking || unsettled)
  )
  const list = listed.length > 0 && (
    <ul
      aria-label={t("notSentList")}
      data-slot="unsent-prompts"
      className="mb-1.5 flex flex-col gap-1.5"
    >
      {listed.map((prompt) => (
        <li
          key={prompt.opId}
          data-delivery={prompt.delivery}
          data-decor-part="notice"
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
            {prompt.attachmentsLost ? (
              <p className="break-words text-muted-foreground">
                {t("attachmentLost")}
              </p>
            ) : null}
          </div>
          <div className="ms-auto flex shrink-0 items-center gap-1">
            {!prompt.held && !behindCutOff && prompt.draft.blocks.length > 0 ? (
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
            ) : null}
            {(prompt.held || prompt.attachmentsLost || behindCutOff) &&
            prompt.draft.blocks.length > 0 ? (
              <Button
                type="button"
                variant="outline"
                size="xs"
                onClick={() => putBack(prompt)}
              >
                {t("putBack")}
              </Button>
            ) : null}
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              aria-label={t("dismiss")}
              title={t("dismiss")}
              onClick={() => removeUnsentPrompt(owner, prompt.opId)}
            >
              <X />
            </Button>
          </div>
        </li>
      ))}
    </ul>
  )
  return (
    <>
      {silent ? (
        <p role="status" className="mb-1.5 px-3 text-xs text-muted-foreground">
          {t("waitingForAnswer")}
        </p>
      ) : null}
      {list}
    </>
  )
}
