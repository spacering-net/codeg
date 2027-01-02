import { describe, expect, it } from "vitest"

import {
  CODEX_COMPAT_OVERRIDES,
  parseClaudeProviderModel,
  parseCodexModelConfig,
} from "@/lib/types"

import { mainModelOf, modelValueFor, needsModel } from "./source-models"

describe("modelValueFor", () => {
  it("makes every tier of Claude Code the one model of another vendor", () => {
    const tiersOf = (id: string) =>
      parseClaudeProviderModel(modelValueFor("claude_code", id))
    expect(tiersOf(" glm-5 ")).toEqual({
      main: "glm-5",
      haiku: "glm-5",
      sonnet: "glm-5",
      opus: "glm-5",
      fable: "glm-5",
    })
    const own = "anthropic/claude-opus-5"
    expect(tiersOf(own)).toEqual({ main: own })
  })

  it("tells Codex to talk the public API to another vendor's model", () => {
    const customOf = (id: string) =>
      parseCodexModelConfig(modelValueFor("codex", id)).customs[0]
    expect(customOf("deepseek-v4").overrides).toEqual(CODEX_COMPAT_OVERRIDES)
    expect(customOf("gpt-5.5").overrides).toBeUndefined()
  })

  it("is the id itself for the other agents, and nothing for none", () => {
    expect(modelValueFor("gemini", "gemini-3-pro")).toBe("gemini-3-pro")
    expect(modelValueFor("claude_code", "  ")).toBeNull()
  })
})

describe("mainModelOf", () => {
  it("reads back what was written, for every form there is", () => {
    for (const kind of ["claude_code", "codex", "antigravity", "gemini"]) {
      expect(mainModelOf(kind, modelValueFor(kind, "glm-5"))).toBe("glm-5")
    }
  })

  it("is the first of a Codex list without a default", () => {
    const first = JSON.stringify({ customs: [{ slug: "a" }, { slug: "b" }] })
    expect(mainModelOf("codex", first)).toBe("a")
    const picked = JSON.stringify({
      customs: [],
      catalog: { format: "openai_list", selected: ["c"] },
    })
    expect(mainModelOf("codex", picked)).toBe("c")
  })

  it("is nothing for a value that names none", () => {
    expect(mainModelOf("claude_code", null)).toBeNull()
    expect(mainModelOf("claude_code", "{}")).toBeNull()
    expect(mainModelOf("codex", " ")).toBeNull()
  })
})

describe("needsModel", () => {
  it("is so when none of an agent's own models is on the list", () => {
    expect(needsModel("claude_code", ["glm-5", "glm-5-air"])).toBe(true)
    expect(needsModel("claude_code", ["glm-5", "claude-opus-5"])).toBe(false)
    expect(needsModel("codex", ["openai/gpt-5.5"])).toBe(false)
  })

  it("can't be told from an empty list, nor for an agent without its own", () => {
    expect(needsModel("claude_code", [])).toBe(false)
    expect(needsModel("open_code", ["glm-5"])).toBe(false)
  })

  it("is always so for an agent that asks for none itself", () => {
    for (const kind of ["kimi_code", "cline", "grok", "copilot", "zcode"]) {
      expect(needsModel(kind, ["kimi-k3"])).toBe(true)
      expect(needsModel(kind, [])).toBe(true)
    }
  })
})
