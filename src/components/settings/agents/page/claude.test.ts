import { describe, expect, it } from "vitest"

import {
  claudeFlagChange,
  claudeModelsChange,
  claudeSettings,
  promptCacheChange,
  thinkingSummariesChange,
} from "./claude"

const stored = (
  config: object | string = {},
  env: Record<string, string> = {}
) => ({
  env,
  config_json: typeof config === "string" ? config : JSON.stringify(config),
})

const FLAGS = {
  CLAUDE_CODE_ATTRIBUTION_HEADER: "0",
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
}

describe("claudeSettings", () => {
  it("reads each setting from where Claude Code does", () => {
    const settings = claudeSettings(
      stored(
        {
          promptCacheTtl: "1h",
          subagentPromptCacheTtl: "5m",
          env: {
            ANTHROPIC_MODEL: "claude-opus-5-5",
            ANTHROPIC_DEFAULT_FABLE_MODEL: "claude-fable-5-1",
            CLAUDE_CODE_ATTRIBUTION_HEADER: "1",
            CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY: "0",
          },
        },
        {
          ANTHROPIC_MODEL: "older",
          ANTHROPIC_BASE_URL: "https://gw.example",
          ANTHROPIC_AUTH_TOKEN: "••••a1b2",
          CLAUDE_CODE_THINKING_DISPLAY: "summarized",
        }
      )
    )
    expect(settings).toMatchObject({
      thinkingSummaries: true,
      attributionHeader: true,
      // Set to anything at all, Claude Code takes it for on.
      gatewayDiscovery: true,
      promptCache: { promptCacheTtl: true, subagentPromptCacheTtl: false },
      endpoint: { baseUrl: "https://gw.example", token: "••••a1b2" },
      error: null,
    })
    expect(settings.models.main).toBe("claude-opus-5-5")
    expect(settings.models.fable).toBe("claude-fable-5-1")
    expect(settings.models.haiku).toBe("")
  })

  it("shows Codeg's side of the two switches nobody set", () => {
    const settings = claudeSettings(stored())
    expect(settings.attributionHeader).toBe(false)
    expect(settings.noNonessentialTraffic).toBe(true)
    expect(settings.gatewayDiscovery).toBe(false)
    expect(settings.thinkingSummaries).toBe(false)
  })

  it("keeps the longer cache for a literal 1h", () => {
    for (const ttl of ["5m", "", "1H", true]) {
      const { promptCache } = claudeSettings(stored({ promptCacheTtl: ttl }))
      expect(promptCache.promptCacheTtl).toBe(false)
    }
  })

  it("has suggestions on until one of Claude's two switches is off", () => {
    const on = (config: object, env = {}) =>
      claudeSettings(stored(config, env)).promptSuggestions
    const variable = (value: string) => ({
      CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION: value,
    })
    expect(on({})).toBe(true)
    expect(on({ promptSuggestionEnabled: false })).toBe(false)
    expect(on({}, variable("0"))).toBe(false)
    // The variable goes before the key, the file's before Codeg's.
    expect(on({ promptSuggestionEnabled: false }, variable("true"))).toBe(true)
    expect(on({ env: variable("False") }, variable("true"))).toBe(false)
  })

  it("says why settings.json can't be read", () => {
    expect(claudeSettings(stored("{ not json")).error).not.toBeNull()
  })
})

describe("what the switches store", () => {
  // Claude Code's own defaults are the other way round: unwritten, the
  // switches would show something that doesn't apply.
  it("writes the two switches that have no value yet with the first change", () => {
    expect(claudeFlagChange(stored(), "attributionHeader", true)).toEqual({
      ...FLAGS,
      CLAUDE_CODE_ATTRIBUTION_HEADER: "1",
    })
    expect(
      claudeFlagChange(
        stored({ env: { CLAUDE_CODE_ATTRIBUTION_HEADER: "1" } }),
        "noNonessentialTraffic",
        false
      )
    ).toEqual({ CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "0" })
  })

  it("takes gateway discovery out again: 0 would leave it on", () => {
    const now = stored({ env: FLAGS })
    expect(claudeFlagChange(now, "gatewayDiscovery", true)).toEqual({
      CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY: "1",
    })
    expect(claudeFlagChange(now, "gatewayDiscovery", false)).toEqual({
      CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY: null,
    })
  })

  it("sets every model by its variable and removes the empty ones", () => {
    const patch = claudeModelsChange(stored({ env: FLAGS }), {
      main: " glm-5 ",
      haiku: "",
    })
    expect(patch.ANTHROPIC_MODEL).toBe("glm-5")
    expect(Object.keys(patch)).toHaveLength(9)
    expect(Object.entries(patch).filter(([, value]) => value !== null)).toEqual(
      [["ANTHROPIC_MODEL", "glm-5"]]
    )
  })

  it("writes 1h or removes the key", () => {
    expect(promptCacheChange("promptCacheTtl", true)).toEqual({
      promptCacheTtl: "1h",
    })
    expect(promptCacheChange("subagentPromptCacheTtl", false)).toEqual({
      subagentPromptCacheTtl: null,
    })
  })

  it("asks for summaries by the one value that is read", () => {
    expect(thinkingSummariesChange(true)).toEqual({
      CLAUDE_CODE_THINKING_DISPLAY: "summarized",
    })
    expect(thinkingSummariesChange(false)).toEqual({
      CLAUDE_CODE_THINKING_DISPLAY: null,
    })
  })
})
