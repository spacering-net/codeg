import { describe, expect, it } from "vitest"

import { withoutDispatchIds } from "./message-list"

describe("a quoted result's words", () => {
  it("name the work, not its dispatch", () => {
    expect(
      withoutDispatchIds(
        'Dispatch d31 "Checkbox page" (kanban task #23) failed: no agent.'
      )
    ).toBe('Work "Checkbox page" (kanban task #23) failed: no agent.')
    expect(withoutDispatchIds("Check of dispatch #9 (round 1): PASS")).toBe(
      "Check of work (round 1): PASS"
    )
    // A board task keeps its number; words inside a title are left as
    // they were written.
    expect(withoutDispatchIds("board task #23 is done")).toBe(
      "board task #23 is done"
    )
    expect(
      withoutDispatchIds('Work "Compare dispatch #9 with #23" is done')
    ).toBe('Work "Compare dispatch #9 with #23" is done')
  })
})
