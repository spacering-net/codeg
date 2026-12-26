import { afterEach, expect, it } from "vitest"

import {
  noteSourceRefusal,
  refusalAsOutcome,
  resetSourceRefusalsForTest,
  settleSourceRefusal,
  useSourceRefusalsStore,
  type SourceRefusal,
} from "./source-refusals-store"

const ASK: SourceRefusal = { code: "source_ask", candidates: ["codex@work"] }
const NONE: SourceRefusal = { code: "no_source", why: { type: "all_off" } }
const kept = () => useSourceRefusalsStore.getState().refused

afterEach(() => resetSourceRefusalsForTest())

it("keeps the last refusal of each conversation until it is settled", () => {
  noteSourceRefusal(5, ASK)
  noteSourceRefusal(6, ASK)
  noteSourceRefusal(5, NONE)
  expect(kept()).toEqual({ 5: NONE, 6: ASK })

  settleSourceRefusal(5)
  expect(kept()).toEqual({ 6: ASK })
  const before = kept()
  settleSourceRefusal(5)
  expect(kept()).toBe(before)
})

it("keeps nothing the conversation itself tells", () => {
  noteSourceRefusal(5, {
    code: "source_gone",
    instance: "codex@work",
    because: "removed",
  })
  noteSourceRefusal(5, { code: "source_busy", tasks: [] })
  expect(kept()).toEqual({})
})

it("says what the picker would", () => {
  expect(refusalAsOutcome(null)).toBeNull()
  expect(refusalAsOutcome(ASK)).toEqual({
    type: "ask_user",
    candidates: ["codex@work"],
  })
  expect(refusalAsOutcome(NONE)).toEqual({
    type: "no_source",
    why: { type: "all_off" },
  })
})
