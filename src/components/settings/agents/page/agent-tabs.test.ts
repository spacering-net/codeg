import { describe, expect, it } from "vitest"

import { agentTabsFor } from "./agent-tabs"

const FILE = { system_instructions_file_path: "/home/me/AGENTS.md" }

describe("agentTabsFor", () => {
  it("shows every part, in one order, where an agent has them all", () => {
    expect(agentTabsFor("claude_code", FILE)).toEqual([
      "sources",
      "defaults",
      "instructions",
      "tools",
      "trust",
      "advanced",
    ])
  })

  it("leaves out what an agent has nothing in", () => {
    // Codeg keeps trust of the agents it drives itself only.
    expect(agentTabsFor("gemini", FILE)).not.toContain("trust")
    // Its model and its mode are picked in the composer.
    expect(agentTabsFor("kimi_code", FILE)).not.toContain("defaults")
    expect(
      agentTabsFor("gemini", { system_instructions_file_path: null })
    ).toEqual(["sources", "defaults", "tools", "advanced"])
  })

  it("knows an agent the user added", () => {
    expect(agentTabsFor("custom:goose", {})).toEqual([
      "sources",
      "tools",
      "advanced",
    ])
  })
})
