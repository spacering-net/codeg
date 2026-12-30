import { renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { Item, ItemBody } from "@/lib/agent-contract"

const api = vi.hoisted(() => ({ getConversationTranscript: vi.fn() }))
vi.mock("@/lib/api/history-transcript", async (original) => ({
  ...(await original<typeof import("@/lib/api/history-transcript")>()),
  getConversationTranscript: api.getConversationTranscript,
}))

import {
  rememberSentEdit,
  resetSentEditsMemoryForTests,
  sentEditsOf,
} from "@/lib/sent-edits"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { useUnrecordedEdits } from "./use-unrecorded-edits"

const CID = 7
const item = (id: string, body: ItemBody): Item => ({
  id,
  status: "completed",
  ...body,
})
const user = (id: string, text: string, opId?: string) =>
  item(id, {
    type: "user_message",
    source: "prompt",
    content: [{ type: "text", text }],
    ...(opId ? { op_id: opId } : {}),
  })
const reply = (id: string, text: string) =>
  item(id, { type: "assistant_text", text })
const kept = [user("u-1", "first"), reply("a-1", "ok")]
const snapshot = (items: Item[]) => ({ seq: 1, items, session: {} })
const holds = (items: Item[]) => Promise.resolve(snapshot(items))

/** What this tab shows: the live transcript has a message from its send on. */
function show(items: Item[]) {
  useConversationRuntimeStore
    .getState()
    .actions.setTranscript(
      CID,
      transcriptFromSnapshot(snapshot(items), "conn-1")
    )
}

function open(settled = true) {
  const onUnrecorded = vi.fn()
  const view = renderHook(
    (props: { settled: boolean }) =>
      useUnrecordedEdits({
        conversationId: CID,
        runtimeId: CID,
        settled: props.settled,
        onUnrecorded,
      }),
    { initialProps: { settled } }
  )
  return { ...view, onUnrecorded }
}

beforeEach(() => {
  vi.useFakeTimers()
  localStorage.clear()
  resetSentEditsMemoryForTests()
  resetConversationRuntimeStore()
  api.getConversationTranscript.mockReset()
  rememberSentEdit({
    id: "optimistic-e",
    conversationId: CID,
    blocks: [{ type: "text", text: "edited" }],
    replacedItemId: "u-old",
    anchor: { itemId: "u-1", text: "first" },
  })
})
afterEach(() => {
  vi.useRealTimers()
})

describe("useUnrecordedEdits", () => {
  it("hands back an edit the agent never wrote down, once (#1577)", async () => {
    api.getConversationTranscript.mockImplementation(() => holds(kept))
    show([...kept, user("u-2", "edited", "optimistic-e")])
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(9_000)
    expect(onUnrecorded).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(onUnrecorded).toHaveBeenCalledTimes(1)
    expect(onUnrecorded.mock.calls[0][0].blocks[0].text).toBe("edited")
    expect(sentEditsOf(CID)).toEqual([])
  })

  it("keeps the edit while the page is hidden", async () => {
    api.getConversationTranscript.mockImplementation(() => holds(kept))
    const visibility = vi.spyOn(document, "visibilityState", "get")
    visibility.mockReturnValue("hidden")
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(onUnrecorded).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toHaveLength(1)

    visibility.mockRestore()
    document.dispatchEvent(new Event("visibilitychange"))
    await vi.advanceTimersByTimeAsync(0)
    expect(onUnrecorded).toHaveBeenCalledTimes(1)
  })

  it("keeps the edit when the page is hidden during the read", async () => {
    let answer = () => {}
    api.getConversationTranscript.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = () => resolve(snapshot(kept))
        })
    )
    api.getConversationTranscript.mockImplementation(() => holds(kept))
    await vi.advanceTimersByTimeAsync(20_000)
    const { onUnrecorded } = open()
    const visibility = vi.spyOn(document, "visibilityState", "get")
    visibility.mockReturnValue("hidden")
    answer()
    await vi.advanceTimersByTimeAsync(0)
    expect(onUnrecorded).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toHaveLength(1)

    visibility.mockRestore()
    document.dispatchEvent(new Event("visibilitychange"))
    await vi.advanceTimersByTimeAsync(0)
    expect(onUnrecorded).toHaveBeenCalledTimes(1)
  })

  it("settles it in the next tab when the first was closed", async () => {
    api.getConversationTranscript.mockImplementation(() => holds(kept))
    const first = open()
    await vi.advanceTimersByTimeAsync(2_000)
    first.unmount()
    resetSentEditsMemoryForTests()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(first.onUnrecorded).not.toHaveBeenCalled()
    const second = open()
    await vi.advanceTimersByTimeAsync(0)
    expect(second.onUnrecorded).toHaveBeenCalledTimes(1)
  })

  it("forgets an edit that reaches the transcript late", async () => {
    api.getConversationTranscript
      .mockImplementationOnce(() => holds(kept))
      .mockImplementation(() => holds([...kept, user("u-2", "edited")]))
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(api.getConversationTranscript).toHaveBeenCalledTimes(2)
    expect(onUnrecorded).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toEqual([])
  })

  it("does not read for an edit answered in this tab, nor while a turn runs", async () => {
    const view = open(false)
    await vi.advanceTimersByTimeAsync(60_000)
    expect(sentEditsOf(CID)).toHaveLength(1)
    show([...kept, user("u-2", "edited", "optimistic-e"), reply("a-2", "done")])
    view.rerender({ settled: true })
    await vi.advanceTimersByTimeAsync(0)
    expect(api.getConversationTranscript).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toEqual([])
  })

  it("keeps the edit when the transcript cannot be read", async () => {
    api.getConversationTranscript.mockRejectedValue(new Error("offline"))
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(600_000)
    expect(api.getConversationTranscript).toHaveBeenCalledTimes(12)
    expect(onUnrecorded).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toHaveLength(1)
  })
})
