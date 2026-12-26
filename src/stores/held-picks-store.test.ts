import { beforeEach, describe, expect, it } from "vitest"

import {
  dropHeldMode,
  dropHeldOption,
  dropHeldPicks,
  heldFor,
  holdMode,
  holdOption,
  resetHeldPicksForTest,
  useHeldPicksStore,
} from "@/stores/held-picks-store"

const CODEX = { agentType: "codex", source: "codex" }
const held = () => useHeldPicksStore.getState().picks["tab-1"]

beforeEach(resetHeldPicksForTest)

describe("held picks", () => {
  it("keeps the last value of each, in the order they were last picked", () => {
    holdOption("tab-1", CODEX, "model", "gpt-6")
    holdOption("tab-1", CODEX, "effort", "high")
    holdOption("tab-1", CODEX, "model", "mini")
    holdMode("tab-1", CODEX, "plan")
    expect(Object.entries(held().options)).toEqual([
      ["effort", "high"],
      ["model", "mini"],
    ])
    expect(held().mode).toBe("plan")
    expect(useHeldPicksStore.getState().picks["tab-2"]).toBeUndefined()
  })

  it("lets go of what the session took, not of a newer pick", () => {
    holdOption("tab-1", CODEX, "model", "gpt-6")
    holdOption("tab-1", CODEX, "model", "mini")
    dropHeldOption("tab-1", "model", "gpt-6")
    expect(held().options).toEqual({ model: "mini" })

    holdMode("tab-1", CODEX, "plan")
    dropHeldOption("tab-1", "model", "mini")
    dropHeldMode("tab-1", "auto")
    expect(held()).toMatchObject({ options: {}, mode: "plan" })
    dropHeldMode("tab-1", "plan")
    expect(held()).toBeUndefined()
  })

  it("starts over for another agent or source", () => {
    holdOption("tab-1", { ...CODEX, source: null }, "model", "gpt-6")
    // Where it runs is known now: still the same picks.
    holdOption("tab-1", CODEX, "effort", "high")
    expect(held().options).toEqual({ model: "gpt-6", effort: "high" })

    const other = { agentType: "codex", source: "codex@work" }
    expect(heldFor(held(), CODEX)).toBe(true)
    expect(heldFor(held(), other)).toBe(false)
    holdOption("tab-1", other, "model", "glm-6")
    expect(held()).toEqual({
      ...other,
      options: { model: "glm-6" },
      mode: null,
    })
  })

  it("lets go of all of them", () => {
    holdOption("tab-1", CODEX, "model", "gpt-6")
    dropHeldPicks("tab-1")
    expect(held()).toBeUndefined()
  })
})
