import { describe, expect, it } from "vitest"

import {
  applyOpenCodeBlock,
  buildOpenCodeNpmOptions,
  doubledModel,
  extractOpenCodeConfigValues,
  openCodeBlockDraft,
  OPENCODE_PROVIDER_NPM_OPTIONS,
  patchOpenCodeConfigText,
  withPickedModels,
  type OpenCodeBlockDraft,
} from "./opencode"

const MODELS = {
  "glm-5.2": { name: "GLM", limit: { context: 128000, output: 8192 } },
  old: { name: "old" },
}

const LEGACY = {
  provider: {
    relay: {
      npm: "@ai-sdk/openai-compatible",
      name: "Relay",
      options: { baseURL: "https://relay.test/v1" },
      models: MODELS,
    },
  },
}

const NATIVE = {
  providers: {
    relay: {
      package: "aisdk:@ai-sdk/openai-compatible",
      name: "Relay",
      settings: { baseURL: "https://relay.test/v1", region: "eu" },
      models: MODELS,
    },
  },
}

/** The config after its `relay` provider went through the form. */
function edited(
  config: object,
  edit: (draft: OpenCodeBlockDraft) => OpenCodeBlockDraft
) {
  const text = JSON.stringify(config)
  const draft = openCodeBlockDraft(
    extractOpenCodeConfigValues(text).providers.relay
  )
  const next = patchOpenCodeConfigText(text, (parsed) =>
    applyOpenCodeBlock(parsed, "relay", edit(draft))
  )
  expect(next.error).toBeNull()
  return JSON.parse(next.configText)
}

describe("extractOpenCodeConfigValues", () => {
  it("reads both models and every provider, of either shape", () => {
    const view = extractOpenCodeConfigValues(
      JSON.stringify({
        ...LEGACY,
        providers: { own: { name: "Own", models: { a: {} } } },
        model: "relay/glm-5.2",
        small_model: "own/a",
        policies: [
          { action: "provider.use", resource: "relay", effect: "deny" },
        ],
      })
    )
    expect(view).toMatchObject({ model: "relay/glm-5.2", smallModel: "own/a" })
    expect(view.providerIds).toEqual(["relay", "own"])
    expect(view.providers.relay).toMatchObject({
      name: "Relay",
      npm: "@ai-sdk/openai-compatible",
      baseUrl: "https://relay.test/v1",
      modelCount: 2,
      enabled: false,
    })
    expect(view.providers.own.enabled).toBe(true)
  })

  it("reads a file with comments, and one that doesn't parse as empty", () => {
    expect(
      extractOpenCodeConfigValues('{\n  // mine\n  "model": "a/b",\n}').model
    ).toBe("a/b")
    expect(extractOpenCodeConfigValues('{"model": ').providerIds).toEqual([])
  })
})

describe("buildOpenCodeNpmOptions", () => {
  it("adds the package a file already names", () => {
    const known = OPENCODE_PROVIDER_NPM_OPTIONS.map(({ value }) => value)
    expect(buildOpenCodeNpmOptions("")).toEqual(known)
    expect(buildOpenCodeNpmOptions("@ai-sdk/xai")).toEqual(known)
    expect(buildOpenCodeNpmOptions(" my-package ")).toEqual([
      ...known,
      "my-package",
    ])
  })
})

describe("applyOpenCodeBlock", () => {
  it("leaves an untouched provider as it was written", () => {
    expect(edited(LEGACY, (draft) => draft)).toEqual(LEGACY)
    expect(edited(NATIVE, (draft) => draft)).toEqual(NATIVE)
  })

  it.each([
    ["provider", LEGACY],
    ["providers", NATIVE],
  ])("keeps a block under `%s` in its own shape", (key, config) => {
    const saved = edited(config, (draft) => ({
      ...draft,
      models: withPickedModels(draft.models, ["glm-5.2", "kimi-k3"]),
    }))
    expect(Object.keys(saved)).toEqual([key])
    expect(saved[key].relay.models).toEqual({
      "glm-5.2": MODELS["glm-5.2"],
      "kimi-k3": { name: "kimi-k3" },
    })
  })

  it("writes the address and the package where the shape has them", () => {
    const change = (draft: OpenCodeBlockDraft) => ({
      ...draft,
      name: "Other",
      npm: "@ai-sdk/anthropic",
      baseUrl: " https://other.test ",
    })
    expect(edited(NATIVE, change).providers.relay).toMatchObject({
      name: "Other",
      package: "aisdk:@ai-sdk/anthropic",
      settings: { baseURL: "https://other.test", region: "eu" },
    })
    expect(edited(LEGACY, change).provider.relay).toMatchObject({
      name: "Other",
      npm: "@ai-sdk/anthropic",
      options: { baseURL: "https://other.test" },
    })
  })

  it("keeps what the form doesn't show under a model's new id", () => {
    const saved = edited(NATIVE, (draft) => ({
      ...draft,
      models: draft.models.map((model) =>
        model.id === "glm-5.2" ? { ...model, id: " glm-6 ", name: "" } : model
      ),
    }))
    expect(saved.providers.relay.models).toEqual({
      "glm-6": { limit: { context: 128000, output: 8192 } },
      old: { name: "old" },
    })
  })

  it("drops a model without an id, and the map with the last of them", () => {
    const saved = edited(NATIVE, (draft) => ({
      ...draft,
      models: [{ from: null, id: " ", name: "x" }],
    }))
    expect(saved.providers.relay).not.toHaveProperty("models")
  })

  it("starts a new provider in OpenCode 2's shape", () => {
    const { configText } = patchOpenCodeConfigText("", (config) =>
      applyOpenCodeBlock(config, "mine", {
        name: "Mine",
        npm: "@ai-sdk/openai-compatible",
        baseUrl: "https://mine.test/v1",
        models: [{ from: null, id: "m", name: "" }],
      })
    )
    expect(JSON.parse(configText)).toEqual({
      providers: {
        mine: {
          name: "Mine",
          package: "aisdk:@ai-sdk/openai-compatible",
          settings: { baseURL: "https://mine.test/v1" },
          models: { m: {} },
        },
      },
    })
  })
})

describe("doubledModel", () => {
  it("names the first id the form has twice", () => {
    const model = (id: string) => ({ from: null, id, name: "" })
    expect(doubledModel([model("a"), model("b")])).toBeNull()
    expect(doubledModel([model(""), model("")])).toBeNull()
    expect(doubledModel([model("a"), model("b"), model(" b ")])).toBe("b")
  })
})

describe("patchOpenCodeConfigText", () => {
  it("keeps the user's comments", () => {
    const { configText } = patchOpenCodeConfigText(
      '{\n  // mine\n  "model": "a/b"\n}',
      (config) => {
        config.model = "a/c"
      }
    )
    expect(configText).toContain("// mine")
    expect(configText).toContain('"a/c"')
  })

  it("refuses to replace a file it can't read", () => {
    const text = '{"model": '
    const next = patchOpenCodeConfigText(text, (config) => {
      config.model = "a/c"
    })
    expect(next.configText).toBe(text)
    expect(next.error).toBeTruthy()
  })
})
