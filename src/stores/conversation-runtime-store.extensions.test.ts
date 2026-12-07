import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("prompt rewrite display", () => {
  it.todo(
    "replaces the optimistic copy with the rewritten display copy by message id"
  )
  it.todo("keeps the state unchanged for an echo without a rewrite")
  it.todo("marks a rewritten prompt with the extensions that rewrote it")
  it.todo("shows which extension sent a prompt from its origin")
  it.todo("finds the original of a rewritten prompt by send id after reload")
})
