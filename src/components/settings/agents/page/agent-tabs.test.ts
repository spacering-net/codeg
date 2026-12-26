import { describe, expect, it } from "vitest"

import { agentTabsFor, firstTabFor } from "./agent-tabs"

const FILE = { system_instructions_file_path: "/home/me/AGENTS.md" }

describe("agentTabsFor", () => {
  it("shows every part, in one order, where an agent has them all", () => {
    expect(agentTabsFor("claude_code", FILE)).toEqual([
      "sources",
      "defaults",
      "instructions",
      "tools",
      "trust",
      "installation",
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
    ).toEqual(["sources", "defaults", "tools", "installation", "advanced"])
  })

  it("knows an agent the user added", () => {
    expect(agentTabsFor("custom:goose", {})).toEqual([
      "sources",
      "tools",
      "installation",
      "advanced",
    ])
  })
})

describe("firstTabFor", () => {
  it("is the installation while that is what is wrong", () => {
    expect(firstTabFor({ type: "not_installed" })).toBe("installation")
    expect(firstTabFor({ type: "too_old" })).toBe("installation")
    expect(firstTabFor({ type: "ready" })).toBe("sources")
    expect(firstTabFor({ type: "sign_in_needed" })).toBe("sources")
    expect(firstTabFor({ type: "off" })).toBe("sources")
  })
})
