"use client"

import { useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { CircleAlert, Copy, Info, ListX } from "lucide-react"
import {
  workTaskAddNote,
  workTaskGuide,
  workTaskMergeUnqueue,
  workTaskRequeue,
  workTaskRetry,
  workTaskReturn,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import {
  canSubmitFollowUp,
  followUpComposerTarget,
  followUpScenario,
  FOLLOW_UP_SCENARIOS,
  type FollowUpIntent,
} from "@/lib/task-follow-up"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { cn, copyTextToClipboard } from "@/lib/utils"
import type { AgentType, WorkTask, WorkTaskGuideDelivery } from "@/lib/types"
import {
  TaskMessageComposer,
  type TaskMessageComposerHandle,
} from "./task-message-composer"
import { guideMode, guideModeSends, type GuideMode } from "./task-guide-mode"
import { guideDrafts } from "./task-guide-drafts"
import { useDictationSend } from "./use-dictation-send"
import {
  canContinueSession,
  TaskRequeueSessionSelect,
} from "./task-requeue-session-select"

/** Whether a task takes guidance ("引导") right now: only a running agent —
 *  one parked on a request still has its turn going, so it counts. */
export function canGuideTask(task: WorkTask): boolean {
  return (
    task.archived_at == null &&
    (task.status === "running" || task.status === "awaiting_input")
  )
}

const DELIVERY_KEYS = {
  steered: "guideSentSteered",
  new_turn: "guideSentNewTurn",
} as const satisfies Record<WorkTaskGuideDelivery, string>

/** What the box says once the task moved on (see `GuideMode`). */
const STATE_KEYS = {
  otherRun: "guideStateOtherRun",
  starting: "guideStateStarting",
  note: "guideStateWaiting",
  followUp: "guideStateReview",
  mergeQueued: "guideStateMergeQueued",
  merging: "guideStateMerging",
  retry: "guideStateFailed",
  requeue: "guideStateCanceled",
  done: "guideStateDone",
  archived: "guideStateArchived",
  gone: "guideStateGone",
} as const satisfies Record<Exclude<GuideMode, "guide">, string>

/** The send button's words, for the modes that send. */
const SEND_KEYS = {
  guide: "followUpSubmit",
  otherRun: "guideSendCurrentRun",
  note: "guideSendNote",
  followUp: "guideSendFollowUp",
  retry: "guideSendRetry",
  requeue: "guideSendRequeue",
} as const

/** The follow-up scenario guidance turns into by default: the user was adding
 *  to work under way, which is what "continue" frames. */
const GUIDE_FOLLOW_UP_INTENT: FollowUpIntent = "continue"

interface TaskGuideBoxProps {
  /** The LIVE row: the box follows the task as it moves on (see `GuideMode`). */
  task: WorkTask
  /** The task is no longer on the board (deleted, or out of view): `task` is
   *  the last row seen, and nothing takes the text. */
  gone?: boolean
  /** `false` while the host closes but still shows the box. */
  open?: boolean
  /** The session's agent when the host already knows it (the session viewer
   *  resolved it); otherwise the task's own setting / folder default. */
  agentType?: AgentType | null
  autoFocus?: boolean
  /** After a send went out — the box is cleared already. */
  onSent?: () => void
  /** Closes the box. Offered once the task moved on, where the host's own
   *  "引导" toggle may be gone with the running state. */
  onDismiss?: () => void
  /** Drawn left of the send button (a dialog's cancel, say). */
  footerStart?: ReactNode
  className?: string
}

/**
 * The box guidance is written in: the board's composer (so a file can be named
 * and a screenshot pasted) and its send. Sending goes straight into the task's
 * live session (`workTaskGuide`), at once — the task keeps running, and the
 * toast says how it went in: into the agent's turn, or as a new one.
 *
 * The task may move on while the user writes. The box then stays with what was
 * typed, says what happened, and offers the send the task takes now — a
 * follow-up in review, a retry, a re-queue, a note for the next run — or, where
 * nothing takes it any more, a copy (see `GuideMode`).
 *
 * The text is read from the EDITOR when the send fires, and a synchronous
 * latch keeps a doubled send key to one request — the same rules as the
 * follow-up box. A failure stays beside the box, with what was typed intact.
 */
export function TaskGuideBox({
  task,
  gone = false,
  open = true,
  agentType,
  autoFocus,
  onSent,
  onDismiss,
  footerStart,
  className,
}: TaskGuideBoxProps) {
  const t = useTranslations("Tasks")
  // The upload-in-flight toast is the conversation composer's own message.
  const tChat = useTranslations("Folder.chat.messageInput")
  // The whole list: a task's worktree is normally not among the open folders.
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const { shortcuts } = useShortcutSettings()
  const composerRef = useRef<TaskMessageComposerHandle>(null)
  const dictation = useDictationSend()
  // Seeded once, from a draft an earlier box for this task left behind.
  const [draft] = useState(() => guideDrafts.get(task.id) ?? null)
  const initialText = draft?.text ?? ""
  const [text, setText] = useState(initialText)
  const [attachments, setAttachments] = useState(0)
  // The run the text is written for (see `guideMode`).
  const [pinnedRun, setPinnedRun] = useState<number | null>(() =>
    draft ? draft.run : canGuideTask(task) ? task.run_seq : null
  )
  const [intent, setIntent] = useState<FollowUpIntent>(GUIDE_FOLLOW_UP_INTENT)
  const [continueSession, setContinueSession] = useState(true)
  const [submitting, setSubmitting] = useState(false)
  // Kept with the mode it happened in: once the task moves on, the box says
  // that instead, and a stale refusal would only contradict it.
  const [error, setError] = useState<{
    mode: GuideMode
    message: string
  } | null>(null)
  /** Synchronous in-flight latch — see `submit`. */
  const submittingRef = useRef(false)

  const mode = guideMode(task, pinnedRun, gone)
  const offerSession = mode === "requeue" && canContinueSession(task)

  const target = followUpComposerTarget({
    task,
    conversationAgentType: agentType ?? null,
    folders: allFolders,
  })

  const hasContent = (value: string, hasAttachments: boolean) => {
    switch (mode) {
      case "followUp":
        return canSubmitFollowUp(intent, value, hasAttachments)
      // Guidance is words; an image rides beside them.
      case "guide":
      case "otherRun":
        return value.trim().length > 0
      default:
        return value.trim().length > 0 || hasAttachments
    }
  }

  const send = async (
    value: string,
    blocks: ReturnType<TaskMessageComposerHandle["getAttachmentBlocks"]>
  ) => {
    switch (mode) {
      case "guide":
      case "otherRun": {
        // The run as shown: one the task started since is refused, and the
        // box then asks (`otherRun`) instead of guiding it unconfirmed.
        const delivery = await workTaskGuide(
          task.id,
          value,
          blocks,
          task.run_seq
        )
        toast.success(t(DELIVERY_KEYS[delivery]))
        setPinnedRun(task.run_seq)
        return
      }
      case "followUp":
        await workTaskReturn(task.id, value, intent, blocks)
        toast.success(t("guideSentFollowUp"))
        break
      case "retry":
        await workTaskRetry(task.id, value, blocks)
        toast.success(t("guideSentRetry"))
        break
      case "requeue":
        await workTaskRequeue(
          task.id,
          value,
          blocks,
          false,
          offerSession ? continueSession : false
        )
        toast.success(t("guideSentRequeue"))
        break
      case "note":
        await workTaskAddNote(task.id, value, blocks)
        toast.success(t("guideSentNote"))
        break
      default:
        return
    }
    // Sent another way: the run that starts from it is the user's own.
    setPinnedRun(null)
  }

  const submit = async () => {
    if (!guideModeSends(mode)) return
    const value = (composerRef.current?.getText() ?? text).trim()
    const blocks = composerRef.current?.getAttachmentBlocks() ?? []
    if (!hasContent(value, blocks.length > 0)) return
    // An unsettled upload has no server-side uri yet, so its block would reach
    // the agent empty. The box keeps its content — this is "wait a moment".
    if (composerRef.current?.hasUploadingImage()) {
      toast.error(tChat("attachUploadInProgress"))
      return
    }
    // A ref, not `submitting`: the send key is read out of a ref inside the
    // editor's own keydown handler, so a second Enter can arrive before React
    // has re-rendered — and here a second request would send it twice.
    if (submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    setError(null)
    try {
      await send(value, blocks)
      guideDrafts.delete(task.id)
      composerRef.current?.clear()
      setText("")
      setAttachments(0)
      onSent?.()
    } catch (e) {
      setError({ mode, message: toErrorMessage(e) })
    } finally {
      submittingRef.current = false
      setSubmitting(false)
    }
  }

  const unqueue = async () => {
    setError(null)
    try {
      await workTaskMergeUnqueue(task.id)
    } catch (e) {
      setError({ mode, message: toErrorMessage(e) })
    }
  }

  const changeText = (value: string) => {
    setText(value)
    // Words typed during a run are written for it: a box that was following
    // whichever run was live (after a follow-up or a restart) pins this one,
    // so a run started later still asks first.
    let run = pinnedRun
    if (run == null && canGuideTask(task)) {
      run = task.run_seq
      setPinnedRun(run)
    }
    if (value.trim()) guideDrafts.set(task.id, { text: value, run })
    else guideDrafts.delete(task.id)
  }

  // Closing the box once the task moved on is letting the words go.
  const dismiss = () => {
    guideDrafts.delete(task.id)
    onDismiss?.()
  }

  const copy = async () => {
    const value = composerRef.current?.getText() ?? text
    if (await copyTextToClipboard(value)) toast.success(t("guideCopied"))
  }

  const sends = guideModeSends(mode)
  const placeholder =
    mode === "followUp"
      ? t(followUpScenario(intent).placeholderKey)
      : t("guidePlaceholder")

  return (
    <div className={cn("flex flex-col gap-2", className)}>
      {mode !== "guide" ? (
        <div
          role="status"
          className="flex items-start gap-2 rounded-lg bg-muted px-2.5 py-2 text-[0.8125rem] leading-snug text-foreground"
        >
          <Info
            className="mt-px size-3.5 shrink-0 text-muted-foreground"
            aria-hidden="true"
          />
          <span className="min-w-0 flex-1 break-words">
            {t(STATE_KEYS[mode])}
          </span>
          {mode === "mergeQueued" ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="-my-1 shrink-0"
              onClick={() => void unqueue()}
            >
              <ListX className="size-3.5" aria-hidden="true" />
              {t("actionUnqueueMerge")}
            </Button>
          ) : null}
        </div>
      ) : null}
      <TaskMessageComposer
        ref={composerRef}
        agentType={target.agentType}
        folderPath={target.folderPath}
        voiceOwner={open ? `task-guide:${task.id}` : null}
        defaultText={initialText}
        placeholder={placeholder}
        ariaLabel={t("actionGuide")}
        autoFocus={autoFocus}
        submitShortcut={shortcuts.send_message}
        newlineShortcut={shortcuts.newline_in_message}
        onChange={changeText}
        onAttachmentsChange={setAttachments}
        onDictation={dictation.onDictation}
        onSubmit={() => void submit()}
      />
      {error && error.mode === mode ? (
        <p
          role="alert"
          className="flex items-start gap-2 rounded-lg bg-destructive/10 px-2.5 py-2 text-[0.8125rem] leading-snug text-destructive"
        >
          <CircleAlert className="mt-px size-3.5 shrink-0" aria-hidden="true" />
          <span className="min-w-0 break-words">{error.message}</span>
        </p>
      ) : null}
      <div className="flex items-center justify-end gap-2">
        {mode === "followUp" ? (
          <Select
            value={intent}
            onValueChange={(v) => setIntent(v as FollowUpIntent)}
          >
            <SelectTrigger
              size="sm"
              className="me-auto w-auto min-w-0 max-w-[14rem] text-xs"
              aria-label={t("actionFollowUp")}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {FOLLOW_UP_SCENARIOS.map((option) => (
                <SelectItem key={option.intent} value={option.intent}>
                  <option.icon
                    className="size-3.5 text-muted-foreground"
                    aria-hidden="true"
                  />
                  {t(option.labelKey)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        ) : null}
        {offerSession ? (
          <TaskRequeueSessionSelect
            value={continueSession}
            onChange={setContinueSession}
            disabled={submitting}
            className="me-auto"
          />
        ) : null}
        {footerStart}
        {mode !== "guide" && onDismiss ? (
          <Button type="button" variant="ghost" size="sm" onClick={dismiss}>
            {t("guideClose")}
          </Button>
        ) : null}
        {mode === "done" || mode === "archived" || mode === "gone" ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => void copy()}
            disabled={!text.trim()}
          >
            <Copy className="size-3.5" aria-hidden="true" />
            {t("guideCopy")}
          </Button>
        ) : null}
        {sends ? (
          <Button
            type="button"
            size="sm"
            onClick={() => dictation.send(() => void submit())}
            disabled={
              submitting ||
              (!dictation.dictating && !hasContent(text, attachments > 0))
            }
          >
            {t(SEND_KEYS[mode as keyof typeof SEND_KEYS])}
          </Button>
        ) : null}
      </div>
    </div>
  )
}
