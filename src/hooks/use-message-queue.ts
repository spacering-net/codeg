"use client"

import { useCallback, useLayoutEffect, useRef } from "react"
import { fitToAgent, useSkillsToFit } from "@/lib/prompt-agent"
import type { AgentType, PromptDraft, PromptHandle } from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import type { PromptOwner, SentBefore } from "@/lib/waiting-prompts"
import { useConversationSourceStore } from "@/stores/conversation-source-store"
import {
  moveWaitingPrompts,
  removeUnsentPrompt,
  selectQueued,
  selectUnsent,
  setEditedPrompt,
  setQueuedPrompts,
  useUnsentPromptsStore,
  writtenNow,
} from "@/stores/unsent-prompts-store"

export interface QueuedMessage {
  id: string
  draft: PromptDraft
  /**
   * The mode this message will be sent under. `null` means "leave the agent's
   * mode alone" — an explicit choice for the answer / plan-notes retry paths,
   * which must not switch mode on their way out.
   *
   * That is why {@link QueuedMessage.adoptSendTimeMode} exists as a separate
   * flag rather than being spelled `modeId === null`: "unknown yet" and
   * "deliberately none" are different intents.
   */
  modeId: string | null
  /** The agent it was written for: its mode, and how it calls a skill, are that
   *  one's. Absent where nobody could say yet. */
  agent?: AgentType
  /**
   * Resolve the mode when this message actually SENDS, ignoring `modeId`.
   *
   * For messages queued before their tab could know its modes — a prompt parked
   * on a brand-new draft by "ask about this selection", which is enqueued while
   * the connection is still coming up. Without it the agent would run in
   * whatever mode it happened to start in while the composer above displayed the
   * user's saved mode.
   */
  adoptSendTimeMode?: boolean
  /**
   * A prompt the backend holds for this row (plan §7.3): an extension already
   * admitted it, and it was rerouted instead of consumed. The row shows the
   * approved display copy (`draft`) and sends this handle in its place, so
   * the hooks do not run on it twice. Absent on every other row.
   */
  promptHandle?: PromptHandle
  /** On its way into the running turn, which hasn't answered yet: should the
   *  page go now, nobody knows whether it arrived. */
  steering?: boolean
  /** It went to the backend before and came back. It goes under the same id
   *  again: the first one may still be on its way there. */
  sent?: SentBefore
}

/** Options for a queued row. */
export interface QueueItemOptions {
  adoptSendTimeMode?: boolean
  /** See {@link QueuedMessage.promptHandle}. */
  promptHandle?: PromptHandle | null
  /** See {@link QueuedMessage.sent}. */
  sent?: SentBefore
}

/** Whether nobody knows if a message took the conversation to another agent
 *  (`ConversationSource.unsettled`): a card of its own asks the user. */
export function isUnsettled(owner: PromptOwner | null): boolean {
  if (typeof owner !== "number") return false
  const { sources } = useConversationSourceStore.getState()
  return Boolean(sources[owner]?.unsettled)
}

/** `item` holding `draft` instead. That is new content, written for the agent
 *  of now: a held prompt was the old one's, and so is the way into the running
 *  turn. */
function withDraft(
  owner: PromptOwner,
  item: QueuedMessage,
  draft: PromptDraft
): QueuedMessage {
  const next = { ...fitToAgent(owner, item), draft }
  delete next.promptHandle
  delete next.steering
  delete next.sent
  return next
}

export interface UseMessageQueueReturn {
  queue: QueuedMessage[]
  enqueue: (
    draft: PromptDraft,
    modeId: string | null,
    opts?: QueueItemOptions
  ) => void
  /**
   * Put a draft back at the FRONT of the queue. Used when an auto-flushed item
   * was dequeued, sent, and bounced (TurnBusyError), or found its connection
   * gone: it must return to the head so it retries before items that were
   * already behind it (FIFO preserved). A bounced held prompt comes back with
   * its handle.
   */
  requeueFront: (
    draft: PromptDraft,
    modeId: string | null,
    opts?: Omit<QueueItemOptions, "adoptSendTimeMode">
  ) => void
  /** Takes the head out to be sent, as it goes to the agent the next message
   *  goes to. `undefined`: none, or none that may go out now. */
  dequeue: () => QueuedMessage | undefined
  /** Take a row out: dropped, or the running turn took `sentDraft`. Then only
   *  while the row still holds that: a row edited meanwhile keeps the edit. */
  remove: (id: string, sentDraft?: PromptDraft) => void
  /** See {@link QueuedMessage.steering}. */
  setSteering: (id: string, steering: boolean) => void
  reorder: (items: QueuedMessage[]) => void
  /** Prioritize a still-queued item using its latest draft and mode. */
  moveToFront: (id: string) => void
  /** Save an edit of a row. An edit drops the row's held prompt: what the
   *  user changed is sent, and admitted, afresh. A row that went out while its
   *  edit waited for a dictated text comes back with the edit: the correction
   *  is not lost with it. */
  updateItem: (id: string, draft: PromptDraft) => void
  /** Turn a still-queued row into a held prompt (a queued steer the backend
   *  admitted and rerouted): it shows `draft`, the display copy, and sends
   *  `promptHandle`. Only while the row still holds `sentDraft`, the draft
   *  that was steered: a row edited meanwhile keeps the edit. Leaves editing
   *  alone. */
  holdItem: (
    id: string,
    draft: PromptDraft,
    promptHandle: PromptHandle,
    sentDraft: PromptDraft
  ) => void
  /**
   * The queue length, read SYNCHRONOUSLY from the store — it reflects the
   * same-tick result of an enqueue/requeue/dequeue, before React commits the
   * next render. Callers gating on "is the queue non-empty right now" — the
   * direct-send routing — must use this rather than `queue.length` (which lags
   * a render).
   */
  getQueueLength: () => number
  editingItemId: string | null
  startEditing: (id: string) => void
  cancelEditing: () => void
}

/**
 * The messages queued for `owner`: its conversation, or its draft tab until
 * there is one. They live outside the view (`unsent-prompts-store`, which also
 * stores them), so a view that is mounted anew — its tab moved to another
 * tile — still has them.
 */
export function useMessageQueue(owner: PromptOwner): UseMessageQueueReturn {
  const queue = useUnsentPromptsStore((s) => selectQueued(s, owner))
  const editingItemId = useUnsentPromptsStore(
    (s) => s.editing[owner]?.id ?? null
  )
  useSkillsToFit(owner, queue)
  // The callbacks are held on to across a send, during which a draft becomes
  // a conversation: they go by the owner of now.
  const ownerRef = useRef(owner)
  useLayoutEffect(() => {
    const before = ownerRef.current
    ownerRef.current = owner
    if (typeof before === "string" && typeof owner === "number") {
      moveWaitingPrompts(before, owner)
    }
  }, [owner])

  // The queue as it is NOW, unlike `queue`, which lags until React renders.
  // Whatever must observe the same-tick result of a mutation — the direct-send
  // queue routing — goes through this. Without it, a bounce that re-queues a
  // draft leaves a window where a caller still sees an empty queue.
  const current = useCallback(
    () => selectQueued(useUnsentPromptsStore.getState(), ownerRef.current),
    []
  )
  const commit = useCallback((next: QueuedMessage[]) => {
    setQueuedPrompts(ownerRef.current, next)
  }, [])

  const enqueue = useCallback(
    (draft: PromptDraft, modeId: string | null, opts?: QueueItemOptions) => {
      const item: QueuedMessage = {
        id: randomUUID(),
        draft,
        modeId,
        ...(opts?.adoptSendTimeMode ? { adoptSendTimeMode: true } : {}),
        ...(opts?.promptHandle ? { promptHandle: opts.promptHandle } : {}),
        ...(opts?.sent ? { sent: opts.sent } : {}),
      }
      commit([...current(), writtenNow(ownerRef.current, item)])
    },
    [commit, current]
  )

  const requeueFront = useCallback(
    (
      draft: PromptDraft,
      modeId: string | null,
      opts?: Omit<QueueItemOptions, "adoptSendTimeMode">
    ) => {
      const item: QueuedMessage = {
        id: randomUUID(),
        draft,
        modeId,
        ...(opts?.promptHandle ? { promptHandle: opts.promptHandle } : {}),
        ...(opts?.sent ? { sent: opts.sent } : {}),
      }
      commit([writtenNow(ownerRef.current, item), ...current()])
    },
    [commit, current]
  )

  const dequeue = useCallback((): QueuedMessage | undefined => {
    const [head, ...rest] = current()
    // On its way into the running turn: sent now, it would arrive twice.
    if (!head || head.steering) return undefined
    // The user has to say first whether the message before it arrived.
    if (isUnsettled(ownerRef.current)) return undefined
    // From here on its sender keeps it (`trackPromptSend`).
    commit(rest)
    return fitToAgent(ownerRef.current, head)
  }, [commit, current])

  const remove = useCallback(
    (id: string, sentDraft?: PromptDraft) => {
      const owner = ownerRef.current
      const live = current()
      // Its tab closed while it was on its way: it waits there by now.
      const unsent = selectUnsent(useUnsentPromptsStore.getState(), owner)
      const holds =
        live.find((item) => item.id === id)?.draft ??
        unsent.find((prompt) => prompt.opId === id)?.draft
      if (sentDraft && holds && holds !== sentDraft) return
      if (editingItemId === id) setEditedPrompt(owner, null)
      commit(live.filter((item) => item.id !== id))
      removeUnsentPrompt(owner, id)
    },
    [commit, current, editingItemId]
  )

  const setSteering = useCallback(
    (id: string, steering: boolean) => {
      const live = current()
      if (!live.some((item) => item.id === id)) return
      commit(
        live.map((item) => {
          if (item.id !== id) return item
          const next = { ...item }
          if (steering) next.steering = true
          else delete next.steering
          return next
        })
      )
    },
    [commit, current]
  )

  const reorder = useCallback(
    (items: QueuedMessage[]) => {
      // Apply a reorder ONLY if it is a true permutation of the live queue, and
      // rebuild it from the AUTHORITATIVE items rather than the caller's
      // (possibly stale) objects. A drag emission carries the queue order from
      // the render it began in; if the live queue changed since (dequeue /
      // requeue / remove / updateItem), the dragged array is stale. Reject any
      // length mismatch, unknown id, or repeated id (e.g. `[A, A]` would
      // otherwise drop `B` and duplicate `A`); commit the current item objects
      // in the requested order so a concurrent `updateItem` isn't clobbered.
      const live = current()
      if (items.length !== live.length) return
      const byId = new Map(live.map((item) => [item.id, item]))
      const seen = new Set<string>()
      const next: QueuedMessage[] = []
      for (const item of items) {
        const authoritative = byId.get(item.id)
        if (!authoritative || seen.has(item.id)) return
        seen.add(item.id)
        next.push(authoritative)
      }
      commit(next)
    },
    [commit, current]
  )

  const updateItem = useCallback(
    (id: string, draft: PromptDraft) => {
      const live = current()
      const edited = useUnsentPromptsStore.getState().editing[ownerRef.current]
      const gone = !live.some((item) => item.id === id)
      const rows = gone && edited?.id === id ? [...live, edited] : live
      commit(
        rows.map((item) =>
          item.id === id ? withDraft(ownerRef.current, item, draft) : item
        )
      )
      setEditedPrompt(ownerRef.current, null)
    },
    [commit, current]
  )

  const holdItem = useCallback(
    (
      id: string,
      draft: PromptDraft,
      promptHandle: PromptHandle,
      sentDraft: PromptDraft
    ) => {
      const live = current()
      const target = live.find((item) => item.id === id)
      if (!target || target.draft !== sentDraft) return
      commit(
        live.map((item) =>
          item.id === id ? { ...item, draft, promptHandle } : item
        )
      )
    },
    [commit, current]
  )

  const moveToFront = useCallback(
    (id: string) => {
      const live = current()
      const index = live.findIndex((item) => item.id === id)
      if (index <= 0) return
      commit([live[index], ...live.filter((item) => item.id !== id)])
    },
    [commit, current]
  )

  const getQueueLength = useCallback(() => current().length, [current])

  const startEditing = useCallback(
    (id: string) => {
      const item = current().find((queued) => queued.id === id)
      setEditedPrompt(ownerRef.current, item ?? null)
    },
    [current]
  )

  const cancelEditing = useCallback(() => {
    setEditedPrompt(ownerRef.current, null)
  }, [])

  return {
    queue,
    enqueue,
    requeueFront,
    dequeue,
    remove,
    setSteering,
    reorder,
    moveToFront,
    updateItem,
    holdItem,
    getQueueLength,
    editingItemId,
    startEditing,
    cancelEditing,
  }
}
