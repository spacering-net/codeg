import { describe, expect, it } from "vitest"

import { collabAgentIsAtWork, collabAgentsOf, sessionIdOf } from "@/lib/collab"
import {
  collabAgentFixture as agent,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"

describe("sessionIdOf", () => {
  it("reads one written as a number or as its digits, and nothing else", () => {
    expect(sessionIdOf(10207)).toBe(10207)
    expect(sessionIdOf(" 10207 ")).toBe(10207)
    for (const other of ["", "ui", "10207a", "-1", 1.5, null, undefined, {}]) {
      expect(sessionIdOf(other)).toBeNull()
    }
  })
})

describe("collabAgentsOf", () => {
  it("lists the agents a conversation started itself, bar those deleted", () => {
    const gone = agent({ conversation_id: 2, deleted: true })
    const there = agent({ conversation_id: 3 })
    const below = agent({ conversation_id: 4, parent_id: 3 })
    const tree = collabTreeFixture([gone, there, below])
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
