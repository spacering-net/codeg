import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it } from "vitest"
import type { Item } from "@/lib/agent-contract"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"
import { useVisibleRuntimeSession } from "./use-visible-runtime-session"

/** Show `text` as the reply of conversation `cid`'s running turn: a new
 *  transcript, as every streamed delta makes one. */
function stream(cid: number, text: string): void {
  const reply: Item = {
    id: "a1",
    turn_id: "t1",
    type: "assistant_text",
    status: "in_progress",
    text,
  }
  useConversationRuntimeStore.getState().actions.setTranscript(
    cid,
    transcriptFromSnapshot(
      {
        seq: 1,
        turns: [{ turn_id: "t1", attempt: 1 }],
        items: [reply],
        session: {},
      },
      `conn-${cid}`
    )
  )
}

/** The reply text the snapshot's session shows. */
function replyOf(session: ConversationRuntimeSession | null): string | null {
  const item = session?.transcript?.items[0]
  return item?.type === "assistant_text" ? item.text : null
}

describe("useVisibleRuntimeSession", () => {
  beforeEach(() => {
    resetConversationRuntimeStore()
  })
  afterEach(() => {
    cleanup()
    resetConversationRuntimeStore()
  })

  it("ignores streaming updates while hidden and catches up synchronously on reveal", () => {
    let renders = 0

    const { result, rerender } = renderHook(
      ({ cid, live }: { cid: number; live: boolean }) => {
        renders += 1
        return useVisibleRuntimeSession(cid, live)
      },
      { initialProps: { cid: 10, live: true } }
    )

    act(() => stream(10, "chunk-1"))
    expect(replyOf(result.current.session)).toBe("chunk-1")

    // Hide the tab.
    rerender({ cid: 10, live: false })
    const rendersWhenHidden = renders

    // Stream 20 updates while hidden: zero re-renders.
    act(() => {
      for (let i = 2; i <= 21; i++) stream(10, `chunk-${i}`)
    })
    expect(renders).toBe(rendersWhenHidden)
    expect(replyOf(result.current.session)).toBe("chunk-1")

    // Reveal the tab: catches up on that exact render with no stale frame.
    rerender({ cid: 10, live: true })
    expect(renders).toBe(rendersWhenHidden + 1)
    expect(replyOf(result.current.session)).toBe("chunk-21")
    expect(result.current.timeline).toHaveLength(1)
    expect(result.current.timeline[0]!.live).toBe(true)
  })

  it("refreshes once if conversationId changes while hidden, then stays paused", () => {
    act(() => {
      stream(1, "on-one")
      stream(2, "on-two")
    })

    let renders = 0
    const { result, rerender } = renderHook(
      ({ cid, live }: { cid: number; live: boolean }) => {
        renders += 1
        return useVisibleRuntimeSession(cid, live)
      },
      { initialProps: { cid: 1, live: false } }
    )

    rerender({ cid: 2, live: false })
    expect(replyOf(result.current.session)).toBe("on-two")

    const afterSwitch = renders
    act(() => stream(2, "later-on-two"))
    expect(renders).toBe(afterSwitch)
  })
})
