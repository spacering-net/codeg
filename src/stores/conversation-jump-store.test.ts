import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { useConversationJumpStore } from "./conversation-jump-store"

const waiting = () => useConversationJumpStore.getState().jump
const { request, settle } = useConversationJumpStore.getState()

describe("useConversationJumpStore", () => {
  beforeEach(() => {
    vi.useFakeTimers()
    useConversationJumpStore.setState({ jump: null })
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it("holds the last jump asked for, which only its own token settles", () => {
    request(1, { matchId: 10 })
    const first = waiting()!
    request(2, { matchId: 20 })
    const second = waiting()!
    expect(second).toMatchObject({
      conversationId: 2,
      target: { matchId: 20 },
    })
    settle(first.token)
    expect(waiting()).toBe(second)
    settle(second.token)
    expect(waiting()).toBeNull()
  })

  it("lets go of a jump no view takes", () => {
    request(1, { matchId: 10 })
    vi.advanceTimersByTime(9_000)
    expect(waiting()).not.toBeNull()
    vi.advanceTimersByTime(2_000)
    expect(waiting()).toBeNull()
  })

  it("gives a newer jump its own time to be taken", () => {
    request(1, { matchId: 10 })
    vi.advanceTimersByTime(9_000)
    request(2, { matchId: 20 })
    vi.advanceTimersByTime(9_000)
    expect(waiting()?.conversationId).toBe(2)
  })
})
