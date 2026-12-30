"use client"

import {
  useCallback,
  useEffect,
  useRef,
  useSyncExternalStore,
  type RefObject,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import type { StickToBottomContext } from "use-stick-to-bottom"
import type { MessageScrollContextValue } from "@/components/message/message-scroll-context"
import {
  useConversationJumpStore,
  type JumpTarget,
} from "@/stores/conversation-jump-store"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"
import {
  rowOfItem,
  type AlignRow,
  type ConversationJumper,
  type JumpRow,
} from "./conversation-jumper"

interface ConversationJumpOptions {
  conversationId: number
  /** The row the conversation is stored in, which jumps are asked for by: a
   *  tab that began as a draft goes by an id of its own. */
  dbConversationId: number | null
  /** The view takes the jumps asked for through `useConversationJumpStore`:
   *  the conversation page does, not a card or a drawer that shows the
   *  conversation beside it. */
  takesRequests: boolean
  /** Of the views that show a conversation, the active one takes its jump. */
  active: boolean
  /** Its tab is on screen (the window may still be hidden). */
  shown: boolean
  /** `timeline` and `rows` are a held copy while off screen. */
  held: boolean
  /** The transcript the rows are of (`ClientTranscript.loaded`). */
  loaded: object | null
  timeline: readonly TimelineTurnView[]
  /** What the thread draws, by index. */
  rows: readonly JumpRow[]
  scrollApiRef: RefObject<MessageScrollContextValue | null>
  /** What lies over the thread's upper edge, while there is something: a row
   *  lands below it. */
  coverRef?: RefObject<HTMLElement | null>
  /** Bumped with every message sent from the view. */
  sendSignal: number
}

/**
 * Goes to a message of the conversation: one a search found, asked for through
 * `useConversationJumpStore`, or one `goTo` is called with. History above the
 * loaded window is paged in, then the thread scrolls to the message's row and
 * highlights it (`JumpHighlight`).
 *
 * A jump is over once its tab leaves the screen: coming back to it later, the
 * reader finds the thread where it was. A window that is merely hidden holds
 * the jump, and lands it when it is back.
 */
export function useConversationJump(
  jumper: ConversationJumper,
  {
    conversationId,
    dbConversationId,
    takesRequests,
    active,
    shown,
    held,
    loaded,
    timeline,
    rows,
    scrollApiRef,
    coverRef,
    sendSignal,
  }: ConversationJumpOptions
): {
  /** Returns what gives the jump up while it is on its way. */
  goTo: (target: JumpTarget) => () => void
  /** The thread's bottom lock, for `MessageThread`'s `contextRef`. */
  threadRef: RefObject<StickToBottomContext | null>
} {
  const t = useTranslations("ConversationSearch.jump")
  const threadRef = useRef<StickToBottomContext | null>(null)

  const goTo = useCallback(
    (target: JumpTarget) => {
      let leave = () => {}
      const go = () => {
        leave = jumper.begin(conversationId, target, (miss, over) => {
          if (miss === "gone") {
            toast.warning(t("gone"))
            // Where the conversation opens without a message to go to.
            if ("matchId" in target) {
              void threadRef.current?.scrollToBottom("instant")
            }
            return
          }
          const failed = toast.error(t("failed"), {
            action: { label: t("retry"), onClick: go },
          })
          over.addEventListener("abort", () => toast.dismiss(failed))
        })
      }
      go()
      return () => leave()
    },
    [jumper, conversationId, t]
  )

  // Before the effect that takes a request, so that one taken as the view
  // comes up is not dropped with what was there before.
  useEffect(() => {
    if (!shown) return
    return () => jumper.drop()
  }, [jumper, shown, conversationId])

  // A message that is sent takes the thread to its end, and the reply is
  // followed from there: a jump that is still on its way would take it off.
  const sentRef = useRef(sendSignal)
  useEffect(() => {
    if (sentRef.current === sendSignal) return
    sentRef.current = sendSignal
    jumper.drop()
  }, [jumper, sendSignal])

  const request = useConversationJumpStore(({ jump }) =>
    takesRequests && jump?.conversationId === dbConversationId ? jump : null
  )
  useEffect(() => {
    if (!request || !active || !shown) return
    useConversationJumpStore.getState().settle(request.token)
    goTo(request.target)
  }, [request, active, shown, goTo])

  const readArrival = () => jumper.read().arrival
  const arrival = useSyncExternalStore(
    jumper.subscribe,
    readArrival,
    readArrival
  )
  const row =
    arrival !== null && !held && arrival.loaded === loaded
      ? rowOfItem(timeline, rows, arrival.itemId)
      : null
  // By its key, so a reply coming in, which makes new rows with every batch,
  // does not put the scroll off each time.
  const rowKey = row?.key ?? null
  const drawn = useRef({ timeline, rows })
  useEffect(() => {
    drawn.current = { timeline, rows }
  }, [timeline, rows])
  useEffect(() => {
    if (arrival === null || held) return
    if (arrival.loaded !== loaded) {
      arrival.answer("replaced")
      return
    }
    if (rowKey === null) {
      arrival.answer("gone")
      return
    }
    // A frame later, once virtua has settled the history paged in above, and
    // never glided: see `useMessageNavJump`.
    const frame = requestAnimationFrame(() => {
      const align: AlignRow = () => {
        // Where it stands now: history that is still paged in above it moves
        // it, and can give a reply the row an earlier turn of it names.
        const { timeline, rows } = drawn.current
        const at = rowOfItem(timeline, rows, arrival.itemId)
        const thread = scrollApiRef.current
        if (!at || !thread) return true
        const cover = coverRef?.current
        const covered = cover ? cover.offsetTop + cover.offsetHeight : 0
        return thread.alignRow(at.index, covered)
      }
      jumper.land(arrival, rowKey, align, threadRef.current)
    })
    return () => cancelAnimationFrame(frame)
  }, [jumper, arrival, held, loaded, rowKey, scrollApiRef, coverRef])

  return { goTo, threadRef }
}
