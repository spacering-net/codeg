import { renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { MessageTurn } from "@/lib/types"

const api = vi.hoisted(() => ({ getFolderConversation: vi.fn() }))
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  getFolderConversation: api.getFolderConversation,
}))

import {
  rememberSentEdit,
  resetSentEditsMemoryForTests,
  sentEditsOf,
} from "@/lib/sent-edits"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { useUnrecordedEdits } from "./use-unrecorded-edits"

const CID = 7
const turn = (id: string, role: MessageTurn["role"], text: string) =>
  ({
    id,
    role,
    blocks: [{ type: "text", text }],
    timestamp: "2026-12-24T00:00:00Z",
    ...(role === "user" ? { agent_message_id: id } : {}),
  }) as MessageTurn
const kept = [turn("u-1", "user", "first"), turn("a-1", "assistant", "ok")]
const holds = (turns: MessageTurn[]) => Promise.resolve({ turns })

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
  api.getFolderConversation.mockReset()
  rememberSentEdit({
    id: "optimistic-e",
    conversationId: CID,
    blocks: [{ type: "text", text: "edited" }],
    replacedMessageId: "u-old",
    anchor: { agentMessageId: "u-1", text: "first" },
  })
})
afterEach(() => {
  vi.useRealTimers()
})

describe("useUnrecordedEdits", () => {
  it("hands back an edit the agent never wrote down, once (#1577)", async () => {
    api.getFolderConversation.mockImplementation(() => holds(kept))
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(9_000)
    expect(onUnrecorded).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(onUnrecorded).toHaveBeenCalledTimes(1)
    expect(onUnrecorded.mock.calls[0][0].blocks[0].text).toBe("edited")
    expect(sentEditsOf(CID)).toEqual([])
  })

  it("keeps the edit while the page is hidden", async () => {
    api.getFolderConversation.mockImplementation(() => holds(kept))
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
    api.getFolderConversation.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = () => resolve({ turns: kept })
        })
    )
    api.getFolderConversation.mockImplementation(() => holds(kept))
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
    api.getFolderConversation.mockImplementation(() => holds(kept))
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
    api.getFolderConversation
      .mockImplementationOnce(() => holds(kept))
      .mockImplementation(() => holds([...kept, turn("u-2", "user", "edited")]))
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(api.getFolderConversation).toHaveBeenCalledTimes(2)
    expect(onUnrecorded).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toEqual([])
  })

  it("does not read for an edit answered in this tab, nor while a turn runs", async () => {
    const view = open(false)
    await vi.advanceTimersByTimeAsync(60_000)
    expect(sentEditsOf(CID)).toHaveLength(1)
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(
      CID,
      turn("optimistic-e", "user", "edited"),
      "optimistic-e"
    )
    actions.completeTurn(CID, {
      id: "lm",
      role: "assistant",
      content: [{ type: "text", text: "done" }],
      startedAt: 0,
    })
    view.rerender({ settled: true })
    await vi.advanceTimersByTimeAsync(0)
    expect(api.getFolderConversation).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toEqual([])
  })

  it("keeps the edit when the transcript cannot be read", async () => {
    api.getFolderConversation.mockRejectedValue(new Error("offline"))
    const { onUnrecorded } = open()
    await vi.advanceTimersByTimeAsync(600_000)
    expect(api.getFolderConversation).toHaveBeenCalledTimes(12)
    expect(onUnrecorded).not.toHaveBeenCalled()
    expect(sentEditsOf(CID)).toHaveLength(1)
  })
})
