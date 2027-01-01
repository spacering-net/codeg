import { describe, expect, it } from "vitest"

import {
  collabAgentIsAtWork,
  collabAgentNamed,
  collabAgentsOf,
  collabNameKey,
} from "@/lib/collab"
import {
  collabAgentFixture as agent,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"

describe("collabNameKey", () => {
  // The same cases as `acp/collab/names.rs`.
  it("counts names that read the same as the same", () => {
    expect(collabNameKey("Review")).toBe(collabNameKey("review"))
    expect(collabNameKey("ｒｅｖｉｅｗ")).toBe(collabNameKey("review"))
    expect(collabNameKey("e\u0301")).toBe(collabNameKey("\u00e9"))
    expect(collabNameKey("review-1")).not.toBe(collabNameKey("review-2"))
  })
})

describe("finding an agent", () => {
  const gone = agent({ conversation_id: 2, name: "tests", deleted: true })
  const there = agent({ conversation_id: 3, name: "Tests" })
  const below = agent({ conversation_id: 4, name: "sub", parent_id: 3 })
  const tree = collabTreeFixture([gone, there, below])

  it("takes the one that has the name now, else the last that had it", () => {
    expect(collabAgentNamed(tree, "tests")).toBe(there)
    expect(collabAgentNamed(collabTreeFixture([gone]), "tests")).toBe(gone)
    expect(collabAgentNamed(tree, "docs")).toBeNull()
    expect(collabAgentNamed(null, "tests")).toBeNull()
  })

  it("lists the agents a conversation started itself", () => {
    expect(collabAgentsOf(tree, 1)).toEqual([there])
    expect(collabAgentsOf(tree, 3)).toEqual([below])
  })
})

describe("collabAgentIsAtWork", () => {
  it("counts whatever holds one up as work left", () => {
    const atWork = (status: Parameters<typeof agent>[0]) =>
      collabAgentIsAtWork(agent(status))
    expect(atWork({ status: "waiting_for_limit" })).toBe(true)
    expect(atWork({ status: "waiting_for_user" })).toBe(true)
    expect(atWork({ status: "waiting_for_agents" })).toBe(true)
    expect(atWork({ status: "completed" })).toBe(false)
    expect(atWork({ status: "stopped" })).toBe(false)
  })
})
