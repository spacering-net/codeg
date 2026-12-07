import { expect, it } from "vitest"

import { noteTurnFailure, recentTurnFailure } from "./turn-failures"

it("keeps the latest failure with the same text", () => {
  noteTurnFailure("Rate limit reached", true, 1_000)
  noteTurnFailure("Rate limit reached", false, 5_000)
  expect(recentTurnFailure("Rate limit reached")).toEqual({
    at: 5_000,
    limit: true,
  })
  // A replay of the earlier one does not move it back.
  noteTurnFailure("Rate limit reached", false, 1_000)
  expect(recentTurnFailure("Rate limit reached")?.at).toBe(5_000)
})
