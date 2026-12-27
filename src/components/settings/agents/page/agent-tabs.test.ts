import { describe, expect, it } from "vitest"

import { agentTabsFor, firstTabFor } from "./agent-tabs"

const FILE = { system_instructions_file_path: "/home/me/AGENTS.md" }

describe("agentTabsFor", () => {
  it("shows every part, in one order, where an agent has them all", () => {
    expect(agentTabsFor("claude_code", FILE)).toEqual([
      "version",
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
    ).toEqual(["version", "sources", "defaults", "tools", "advanced"])
  })

  it("knows an agent the user added", () => {
    expect(agentTabsFor("custom:goose", {})).toEqual([
      "version",
      "sources",
      "tools",
      "advanced",
    ])
  })
})

describe("firstTabFor", () => {
  it("is the one with something to do in it, the program first", () => {
    const problem = { type: "sign_in_needed" } as const
    expect(firstTabFor({ program: { type: "too_old" }, problem })).toBe(
      "version"
    )
    expect(
      firstTabFor({ program: { type: "not_installed" }, problem: null })
    ).toBe("version")
    expect(firstTabFor({ program: null, problem })).toBe("sources")
    expect(firstTabFor({ program: { type: "checking" }, problem })).toBe(
      "sources"
    )
    expect(firstTabFor({ program: null, problem: null })).toBeNull()
  })
})
