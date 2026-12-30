import { describe, expect, it } from "vitest"

import { getAgentColor, getAgentLabel } from "@/lib/custom-agents"
import { MCP_APP_TYPES } from "@/lib/mcp/types"
import {
  AGENT_DISPLAY_ORDER,
  ALL_AGENT_TYPES,
  compareAgentType,
  isCustomAgentType,
} from "@/lib/types"

describe("GitHub Copilot built-in identity", () => {
  it("appears exactly once, last, in every list of the built-in agents", () => {
    for (const list of [ALL_AGENT_TYPES, AGENT_DISPLAY_ORDER, MCP_APP_TYPES]) {
      expect(list.indexOf("copilot")).toBe(list.length - 1)
    }
    expect(isCustomAgentType("copilot")).toBe(false)
    expect(compareAgentType("copilot", "custom:test")).toBeLessThan(0)
  })

  it("is not the custom agent of the same program", () => {
    expect(isCustomAgentType("custom:github-copilot-cli")).toBe(true)
    expect(getAgentLabel("copilot")).toBe("GitHub Copilot")
    expect(getAgentColor("copilot")).toBe("bg-[#24292F]")
  })
})
