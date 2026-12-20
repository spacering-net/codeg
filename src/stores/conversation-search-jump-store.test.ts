import { describe, expect, it, beforeEach } from "vitest"
import { useConversationSearchJumpStore } from "./conversation-search-jump-store"

describe("useConversationSearchJumpStore", () => {
  beforeEach(() => {
    useConversationSearchJumpStore.getState().clearJump()
  })

  it("records a jump target and only clears matching token", () => {
    const store = useConversationSearchJumpStore.getState()
    const t1 = store.requestJump({
      conversationId: 42,
      turnIndex: 5,
      turnId: "turn-5",
    })
    expect(useConversationSearchJumpStore.getState().target).toMatchObject({
      token: t1,
      conversationId: 42,
      turnIndex: 5,
      turnId: "turn-5",
    })

    const t2 = store.requestJump({
      conversationId: 42,
      turnIndex: 8,
      turnId: "turn-8",
    })
    // Clearing stale token does not drop the newer target.
    store.clearJump(t1)
    expect(useConversationSearchJumpStore.getState().target?.token).toBe(t2)

    store.clearJump(t2)
    expect(useConversationSearchJumpStore.getState().target).toBeNull()
  })
})
