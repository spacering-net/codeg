import { describe, expect, it } from "vitest"

import {
  isRelativePiFolder,
  piDraftOf,
  piDraftWith,
  piDraftWithProvider,
  piLevelUnlisted,
  piModelsProtocol,
  piProblem,
  piStoredModels,
  piThinkingLevelOf,
  piUpdateOf,
  type PiConfig,
} from "./pi"

const BUILT_IN: PiConfig = {
  defaultProvider: "openai",
  defaultModel: "gpt-5.6-sol",
  defaultThinkingLevel: "max",
  authProviders: ["openai"],
  customProviders: [],
}

const OWN: PiConfig = {
  defaultProvider: "my-proxy",
  defaultModel: "local-model",
  defaultThinkingLevel: "high",
  authProviders: ["my-proxy"],
  customProviders: [
    {
      id: "my-proxy",
      baseUrl: "https://proxy.example/v1",
      api: "anthropic-messages",
      models: [
        {
          id: "local-model",
          reasoning: true,
          thinkingLevelMap: { minimal: null, xhigh: null, max: null },
        },
        { id: "plain", reasoning: null, thinkingLevelMap: {} },
      ],
    },
  ],
}

describe("isRelativePiFolder", () => {
  it("takes the home folder and full paths of either system", () => {
    for (const path of [
      "",
      "  ",
      "~",
      "~/.pi/agent",
      "/srv/pi",
      "C:\\pi",
      "D:/pi",
      "\\\\srv\\share",
    ]) {
      expect(isRelativePiFolder(path)).toBe(false)
    }
  })

  it("names what Pi would look for in the folder it is started in", () => {
    for (const path of ["pi", "./pi", "../pi", "~other/pi", "C:pi"]) {
      expect(isRelativePiFolder(path)).toBe(true)
    }
  })
})

describe("piModelsProtocol", () => {
  it("lists models the way the provider's own protocol does", () => {
    expect(piModelsProtocol("anthropic-messages")).toBe("anthropic")
    expect(piModelsProtocol("google-generative-ai")).toBe("gemini")
    expect(piModelsProtocol("openai-completions")).toBe("openai")
    expect(piModelsProtocol("openai-responses")).toBe("openai")
  })
})

describe("piDraftOf", () => {
  it("shows one of Pi's own providers as such", () => {
    const draft = piDraftOf(BUILT_IN)
    expect(draft).toMatchObject({
      custom: false,
      provider: "openai",
      model: "gpt-5.6-sol",
      thinkingLevel: "max",
      apiKey: "",
    })
    expect(draft.reasoning.enabled).toBe(false)
  })

  it("shows a provider of models.json with what its model declares", () => {
    const draft = piDraftOf(OWN)
    expect(draft).toMatchObject({
      custom: true,
      baseUrl: "https://proxy.example/v1",
      api: "anthropic-messages",
      models: null,
    })
    expect(draft.reasoning).toMatchObject({
      enabled: true,
      levels: ["off", "low", "medium", "high"],
    })
    expect(piStoredModels(OWN, " my-proxy ")).toEqual(["local-model", "plain"])
    expect(piStoredModels(OWN, "openai")).toEqual([])
  })
})

describe("piDraftWith", () => {
  const draft = { ...piDraftOf(OWN), models: ["local-model"] }

  it("shows what the file has for another model of the provider", () => {
    const next = piDraftWith(OWN, draft, { model: "plain" })
    expect(next.reasoning.enabled).toBe(false)
    // The list is the provider's, not the model's.
    expect(next.models).toEqual(["local-model"])
    expect(
      piDraftWith(OWN, next, { model: "local-model" }).reasoning.enabled
    ).toBe(true)
  })

  it("drops the edited list with another provider", () => {
    expect(piDraftWith(OWN, draft, { provider: "other" }).models).toBeNull()
  })

  it("keeps an edited declaration while the model stays", () => {
    const edited = piDraftWith(OWN, draft, {
      reasoning: { ...draft.reasoning, levels: ["low"] },
    })
    expect(
      piDraftWith(OWN, edited, { baseUrl: "https://x/v1" }).reasoning.levels
    ).toEqual(["low"])
  })
})

describe("piDraftWithProvider", () => {
  it("starts one of the user's own from the first the file has", () => {
    const next = piDraftWithProvider(
      { ...OWN, defaultProvider: "openai" },
      piDraftOf(BUILT_IN),
      null
    )
    expect(next).toMatchObject({
      custom: true,
      provider: "my-proxy",
      baseUrl: "https://proxy.example/v1",
      api: "anthropic-messages",
    })
  })

  it("starts it empty when the file has none", () => {
    expect(
      piDraftWithProvider(BUILT_IN, piDraftOf(BUILT_IN), null)
    ).toMatchObject({
      custom: true,
      provider: "",
      baseUrl: "",
      api: "openai-completions",
    })
  })

  it("goes back to one of Pi's own", () => {
    expect(piDraftWithProvider(OWN, piDraftOf(OWN), "openai")).toMatchObject({
      custom: false,
      provider: "openai",
    })
  })
})

describe("piProblem", () => {
  const draft = piDraftOf(OWN)

  it("wants a provider and a model, and an address for an own one", () => {
    expect(piProblem(draft)).toBeNull()
    expect(piProblem({ ...draft, provider: " " })).toBe("providerModelRequired")
    expect(piProblem({ ...draft, model: "" })).toBe("providerModelRequired")
    expect(piProblem({ ...draft, baseUrl: "" })).toBe("baseUrlRequired")
    expect(piProblem({ ...piDraftOf(BUILT_IN), baseUrl: "" })).toBeNull()
  })

  it("wants a level for a model that declares reasoning", () => {
    expect(
      piProblem({
        ...draft,
        reasoning: { enabled: true, levels: [], wireValues: {} },
      })
    ).toBe("levelsEmptyError")
  })

  it("refuses a level the own model doesn't declare", () => {
    const max = { ...draft, thinkingLevel: "max" }
    expect(piLevelUnlisted(max)).toBe(true)
    expect(piProblem(max)).toBe("defaultLevelUnlisted")
  })

  it("lets a model of Pi's own lack the level, which is for every model", () => {
    const gpt4 = { ...piDraftOf(BUILT_IN), model: "gpt-4" }
    expect(piLevelUnlisted(gpt4)).toBe(false)
    expect(piProblem(gpt4)).toBeNull()
    expect(piUpdateOf(gpt4).thinkingLevel).toBe("max")
  })
})

describe("piUpdateOf", () => {
  it("sends a built-in provider's fields and nothing of an own one", () => {
    expect(
      piUpdateOf({ ...piDraftOf(BUILT_IN), apiKey: " new-api-key " })
    ).toEqual({
      provider: "openai",
      model: "gpt-5.6-sol",
      thinkingLevel: "max",
      apiKey: "new-api-key",
    })
  })

  it("leaves the stored key and the list on disk alone until edited", () => {
    const update = piUpdateOf(piDraftOf(OWN))
    expect(update.apiKey).toBeUndefined()
    expect(update.customModels).toBeUndefined()
    expect(update).toMatchObject({
      provider: "my-proxy",
      customBaseUrl: "https://proxy.example/v1",
      customApi: "anthropic-messages",
      modelReasoning: {
        reasoning: true,
        thinkingLevelMap: { minimal: null, xhigh: null, max: null },
      },
    })
    expect(
      piUpdateOf({ ...piDraftOf(OWN), models: ["local-model", "new"] })
        .customModels
    ).toEqual(["local-model", "new"])
  })

  it("stores off for an own model that declares no reasoning", () => {
    const draft = piDraftWith(OWN, piDraftOf(OWN), { model: "plain" })
    expect(piThinkingLevelOf(draft)).toBe("off")
    expect(piUpdateOf(draft).thinkingLevel).toBe("off")
  })
})
