import { describe, expect, it } from "vitest"

import type { GrokSettings } from "@/lib/types"

import {
  GROK_REASONING_EFFORT_LEVELS,
  grokDefaultsChange,
  grokEndpointChange,
  grokEndpointOf,
  grokReasoningEffortChoices,
  parsePercent,
  toggleGrokReasoningEffort,
} from "./grok"

const HELD: GrokSettings = {
  default_reasoning_effort: "high",
  permission_mode: "auto",
  custom_model_id: "my-grok",
  custom_base_url: "https://gw.example/v1",
  custom_api_key: "••••a1b2",
  custom_api_backend: "chat_completions",
  custom_context_window: 131072,
  custom_reasoning_efforts: ["low", "high"],
  custom_extra_models: ["my-grok-mini"],
  auto_compact_threshold_percent: 80,
}

describe("Grok's defaults", () => {
  it("send what is set about the endpoint along with a change", () => {
    const { config, shown } = grokDefaultsChange(HELD, {
      permission_mode: null,
    })
    expect(config).toEqual({
      permissionMode: null,
      defaultReasoningEffort: "high",
      customModelId: "my-grok",
      customBaseUrl: "https://gw.example/v1",
      // As it was shown: the stored one stays.
      customApiKey: "••••a1b2",
      customApiBackend: "chat_completions",
      customContextWindow: 131072,
      customReasoningEfforts: null,
      autoCompactThresholdPercent: 80,
    })
    expect(shown).toEqual({ ...HELD, permission_mode: null })
  })

  it("start from nothing where there is no file", () => {
    const { config } = grokDefaultsChange(null, {
      default_reasoning_effort: "low",
    })
    expect(config.defaultReasoningEffort).toBe("low")
    expect(config.customModelId).toBeNull()
  })

  it("read a percentage as typed", () => {
    expect(parsePercent(" ")).toBeNull()
    expect(parsePercent(" 85 ")).toBe(85)
    expect(parsePercent("0")).toBe(0)
    for (const text of ["101", "-1", "8.5", "85%"]) {
      expect(parsePercent(text)).toBeUndefined()
    }
  })
})

describe("Grok's own endpoint", () => {
  const form = grokEndpointOf(HELD)

  it("is stored with the defaults as they are", () => {
    expect(
      grokEndpointChange(HELD, {
        ...form,
        modelId: " other ",
        baseUrl: "",
        contextWindow: "0",
      })
    ).toMatchObject({
      permissionMode: "auto",
      autoCompactThresholdPercent: 80,
      customModelId: "other",
      customBaseUrl: null,
      customApiKey: "••••a1b2",
      customContextWindow: null,
    })
  })

  // Resent, they would undo what was typed into config.toml meanwhile.
  it("sends its levels and other models only once they moved", () => {
    const untouched = grokEndpointChange(HELD, form)
    expect(untouched.customReasoningEfforts).toBeNull()
    expect("customExtraModels" in untouched).toBe(false)

    const moved = grokEndpointChange(HELD, {
      ...form,
      reasoningEfforts: ["high", "low"],
      extraModels: [],
    })
    expect(moved.customReasoningEfforts).toEqual(["high", "low"])
    expect(moved.customExtraModels).toEqual([])
    expect(
      grokEndpointChange(HELD, { ...form, reasoningEfforts: [] })
        .customReasoningEfforts
    ).toEqual([])
  })

  it("goes when its model does, and nothing else with it", () => {
    expect(grokEndpointChange(HELD, { ...form, modelId: "" })).toEqual({
      permissionMode: "auto",
      defaultReasoningEffort: "high",
      customModelId: null,
      customBaseUrl: null,
      customApiKey: null,
      customApiBackend: null,
      customContextWindow: null,
      customReasoningEfforts: null,
      autoCompactThresholdPercent: 80,
    })
  })

  // Only Grok's canonical levels are offered (an unknown one would make Grok
  // drop the whole list); `none` is left out of the chips.
  it("offers Grok's canonical levels, plus any other level already saved", () => {
    expect(grokReasoningEffortChoices([])).toEqual([
      "minimal",
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
    ])
    // A hand-written level stays visible (once) so it can be turned off.
    expect(grokReasoningEffortChoices(["none", "high", "none"])).toEqual([
      ...GROK_REASONING_EFFORT_LEVELS,
      "none",
    ])
  })

  it("adds a level in chip order and drops every copy when turned off", () => {
    expect(toggleGrokReasoningEffort([], "high")).toEqual(["high"])
    expect(toggleGrokReasoningEffort(["high"], "low")).toEqual(["low", "high"])
    // Extras stay, after the canonical levels.
    expect(toggleGrokReasoningEffort(["none", "high"], "low")).toEqual([
      "low",
      "high",
      "none",
    ])
    expect(toggleGrokReasoningEffort(["low", "high", "low"], "low")).toEqual([
      "high",
    ])
    expect(toggleGrokReasoningEffort(["none"], "none")).toEqual([])
  })
})
