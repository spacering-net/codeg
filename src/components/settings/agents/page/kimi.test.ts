import { describe, expect, it } from "vitest"

import {
  KIMI_COMMON_EFFORTS,
  KIMI_DEFAULT_MAX_CONTEXT,
  KIMI_INTERFACE_TYPES,
  kimiBaseUrlForRegion,
  kimiConfigOf,
  kimiDraftFromConfig,
  kimiEffortChoices,
  kimiEndpointRegionFromBaseUrl,
  kimiInterfaceMeta,
  kimiMaxContextForModel,
  kimiOverridingEnvKeys,
  kimiUpdateOf,
  toggleKimiEffort,
  validateKimiDraft,
  type KimiDraft,
} from "./kimi"

describe("kimiEndpointRegionFromBaseUrl", () => {
  it("maps Moonshot endpoints + empty to a region, others to custom", () => {
    expect(kimiEndpointRegionFromBaseUrl("")).toBe("international")
    expect(kimiEndpointRegionFromBaseUrl("https://api.moonshot.ai/v1")).toBe(
      "international"
    )
    expect(kimiEndpointRegionFromBaseUrl("https://api.moonshot.cn/v1")).toBe(
      "china"
    )
    expect(kimiEndpointRegionFromBaseUrl("https://api.deepseek.com/v1")).toBe(
      "custom"
    )
  })

  it("is case-insensitive", () => {
    expect(kimiEndpointRegionFromBaseUrl("HTTPS://API.MOONSHOT.CN/V1")).toBe(
      "china"
    )
  })
})

describe("kimiBaseUrlForRegion", () => {
  it("resolves each region to its endpoint, trimming a custom URL", () => {
    expect(kimiBaseUrlForRegion("international", "")).toBe(
      "https://api.moonshot.ai/v1"
    )
    expect(kimiBaseUrlForRegion("china", "")).toBe("https://api.moonshot.cn/v1")
    expect(kimiBaseUrlForRegion("custom", "  https://x/v1  ")).toBe(
      "https://x/v1"
    )
  })
})

describe("kimiInterfaceMeta + KIMI_INTERFACE_TYPES", () => {
  it("exposes all six interface types in order", () => {
    expect(KIMI_INTERFACE_TYPES.map((m) => m.value)).toEqual([
      "kimi",
      "openai",
      "openai_responses",
      "anthropic",
      "google-genai",
      "vertexai",
    ])
  })

  it("vertexai uses GCP ADC (no API key); kimi defaults to Moonshot", () => {
    expect(kimiInterfaceMeta("vertexai").usesApiKey).toBe(false)
    expect(kimiInterfaceMeta("kimi").defaultBaseUrl).toBe(
      "https://api.moonshot.ai/v1"
    )
  })

  it("only the OpenAI-compatible interfaces demand an explicit base URL", () => {
    // The Anthropic / Google SDKs have a usable built-in endpoint; an
    // OpenAI-compatible one does not, so a blank URL there is a dead config.
    expect(
      KIMI_INTERFACE_TYPES.filter((m) => m.requiresBaseUrl).map((m) => m.value)
    ).toEqual(["openai", "openai_responses"])
  })

  it("falls back to kimi for an unknown type", () => {
    // @ts-expect-error testing the runtime fallback for an out-of-range value
    expect(kimiInterfaceMeta("nope").value).toBe("kimi")
  })
})

describe("kimiConfigOf", () => {
  it("returns an empty object for blank or invalid JSON", () => {
    expect(kimiConfigOf(null)).toEqual({})
    expect(kimiConfigOf("")).toEqual({})
    expect(kimiConfigOf("{not json")).toEqual({})
  })

  it("parses a managed projection incl. gate-credential flags", () => {
    const cfg = kimiConfigOf(
      JSON.stringify({
        interfaceType: "anthropic",
        key: "sk",
        hasManagedBlock: true,
        credentialPresent: true,
        credentialSynthetic: true,
      })
    )
    expect(cfg.interfaceType).toBe("anthropic")
    expect(cfg.key).toBe("sk")
    expect(cfg.hasManagedBlock).toBe(true)
    expect(cfg.credentialPresent).toBe(true)
    expect(cfg.credentialSynthetic).toBe(true)
  })
})

describe("kimiMaxContextForModel", () => {
  it("resolves the documented window for a known id, trimming input", () => {
    expect(kimiMaxContextForModel("k3")).toBe(1_048_576)
    expect(kimiMaxContextForModel("  kimi-for-coding  ")).toBe(262_144)
    expect(kimiMaxContextForModel("kimi-for-coding-highspeed")).toBe(262_144)
  })

  it("returns null rather than guessing for an unrecognized id", () => {
    // Open-platform ids don't overlap the documented managed ones, so a fuzzy
    // match would silently write a wrong window.
    expect(kimiMaxContextForModel("kimi-k2.7-code")).toBeNull()
    expect(kimiMaxContextForModel("")).toBeNull()
  })
})

describe("kimiDraftFromConfig", () => {
  it("materializes the backend's silent context fallback for a blank config", () => {
    const seeded = kimiDraftFromConfig({})
    // The backend substitutes this when the field is empty; showing it up front
    // means the number on screen is the number that gets written.
    expect(seeded.maxContext).toBe(String(KIMI_DEFAULT_MAX_CONTEXT))
    expect(seeded.interfaceType).toBe("kimi")
    expect(seeded.region).toBe("international")
    expect(seeded.model).toBe("")
  })

  it("round-trips a full projection", () => {
    expect(
      kimiDraftFromConfig({
        interfaceType: "openai",
        baseUrl: "https://api.deepseek.com/v1",
        key: "sk-x",
        authType: "env",
        modelId: "deepseek-chat",
        maxContextSize: 65_536,
        hasManagedBlock: true,
      })
    ).toMatchObject({
      interfaceType: "openai",
      region: "custom",
      baseUrl: "https://api.deepseek.com/v1",
      authType: "env",
      apiKey: "sk-x",
      model: "deepseek-chat",
      maxContext: "65536",
    })
  })
})

/** A valid api-key draft; individual tests override one field at a time. */
function draft(overrides: Partial<KimiDraft> = {}): KimiDraft {
  return {
    ...kimiDraftFromConfig({}),
    apiKey: "sk-test",
    model: "kimi-k2.7-code",
    ...overrides,
  }
}

describe("validateKimiDraft", () => {
  it("accepts the happy path (kimi + a region + key + model + context)", () => {
    expect(validateKimiDraft(draft())).toEqual({})
  })

  it("requires the model the backend rejects a save without", () => {
    expect(validateKimiDraft(draft({ model: "   " })).model).toBe(
      "errorModelRequired"
    )
  })

  it("requires a positive integer context window", () => {
    expect(validateKimiDraft(draft({ maxContext: "" })).maxContext).toBe(
      "errorMaxContextRequired"
    )
    expect(validateKimiDraft(draft({ maxContext: "abc" })).maxContext).toBe(
      "errorMaxContextInvalid"
    )
    expect(validateKimiDraft(draft({ maxContext: "0" })).maxContext).toBe(
      "errorMaxContextInvalid"
    )
    expect(validateKimiDraft(draft({ maxContext: "-5" })).maxContext).toBe(
      "errorMaxContextInvalid"
    )
    expect(validateKimiDraft(draft({ maxContext: "1.5" })).maxContext).toBe(
      "errorMaxContextInvalid"
    )
  })

  it("requires an API key for every key-based interface", () => {
    expect(validateKimiDraft(draft({ apiKey: " " })).apiKey).toBe(
      "errorApiKeyRequired"
    )
    expect(validateKimiDraft(draft({ apiKey: "sk\nx" })).apiKey).toBe(
      "errorApiKeyInvalid"
    )
  })

  it("swaps the key requirement for a GCP project on vertexai", () => {
    const vertex = draft({ interfaceType: "vertexai", apiKey: "" })
    expect(validateKimiDraft(vertex).apiKey).toBeUndefined()
    expect(validateKimiDraft(vertex).vertexProject).toBe(
      "errorVertexProjectRequired"
    )
    expect(
      validateKimiDraft({ ...vertex, vertexProject: "p" }).vertexProject
    ).toBeUndefined()
  })

  it("requires a URL for kimi's custom region and for OpenAI-compatible", () => {
    expect(
      validateKimiDraft(draft({ region: "custom", baseUrl: "" })).baseUrl
    ).toBe("errorBaseUrlRequired")
    expect(
      validateKimiDraft(draft({ interfaceType: "openai", baseUrl: "" })).baseUrl
    ).toBe("errorBaseUrlRequired")
  })

  it("leaves the URL optional where the provider SDK has a default", () => {
    expect(
      validateKimiDraft(draft({ interfaceType: "anthropic", baseUrl: "" }))
        .baseUrl
    ).toBeUndefined()
  })

  it("rejects a default level that is not among the offered ones", () => {
    // kimi silently clamps an unlisted default to the middle entry, so the
    // composer would open on a level the user never picked.
    expect(
      validateKimiDraft(
        draft({
          reasoningEnabled: true,
          supportEfforts: ["low", "high"],
          defaultEffort: "max",
        })
      ).defaultEffort
    ).toBe("errorDefaultEffortUnlisted")
    expect(
      validateKimiDraft(
        draft({
          reasoningEnabled: true,
          supportEfforts: ["low", "high"],
          defaultEffort: "high",
        })
      ).defaultEffort
    ).toBeUndefined()
  })

  it("ignores the default level while reasoning is off", () => {
    expect(
      validateKimiDraft(
        draft({
          reasoningEnabled: false,
          supportEfforts: [],
          defaultEffort: "max",
        })
      ).defaultEffort
    ).toBeUndefined()
  })

  it("rejects a URL without an http(s) scheme", () => {
    expect(
      validateKimiDraft(draft({ region: "custom", baseUrl: "api.example.com" }))
        .baseUrl
    ).toBe("errorBaseUrlInvalid")
    expect(
      validateKimiDraft(
        draft({ region: "custom", baseUrl: "http://localhost:8080/v1" })
      ).baseUrl
    ).toBeUndefined()
  })
})

describe("reasoning metadata in kimiDraftFromConfig", () => {
  it("reads reasoning as off when the model declares no capabilities", () => {
    // kimi treats an absent capabilities array as "allow everything" AND
    // advertises no Thinking picker, so this must NOT read back as reasoning
    // enabled.
    const seeded = kimiDraftFromConfig({ interfaceType: "kimi", modelId: "m" })
    expect(seeded.reasoningEnabled).toBe(false)
    expect(seeded.alwaysThinking).toBe(false)
    expect(seeded.supportEfforts).toEqual([])
    expect(seeded.defaultEffort).toBe("")
    // What codeg writes with reasoning off from Kimi 2.10.1 on: the input
    // modalities alone are not reasoning.
    expect(
      kimiDraftFromConfig({
        interfaceType: "kimi",
        modelId: "m",
        capabilities: ["image_in", "video_in", "tool_use"],
      }).reasoningEnabled
    ).toBe(false)
  })

  it("reads either thinking capability as enabled, and always_thinking too", () => {
    expect(
      kimiDraftFromConfig({ capabilities: ["thinking", "image_in"] })
    ).toMatchObject({ reasoningEnabled: true, alwaysThinking: false })
    expect(
      kimiDraftFromConfig({ capabilities: ["always_thinking"] })
    ).toMatchObject({ reasoningEnabled: true, alwaysThinking: true })
  })

  it("round-trips the effort list and default", () => {
    expect(
      kimiDraftFromConfig({
        capabilities: ["thinking"],
        supportEfforts: ["low", "high"],
        defaultEffort: "high",
      })
    ).toMatchObject({ supportEfforts: ["low", "high"], defaultEffort: "high" })
  })
})

describe("kimiOverridingEnvKeys", () => {
  it("reports only the KIMI_MODEL_* keys that actually carry a value", () => {
    expect(
      kimiOverridingEnvKeys({
        KIMI_MODEL_API_KEY: "sk",
        KIMI_MODEL_NAME: "  ",
        OTHER: "x",
      })
    ).toEqual(["KIMI_MODEL_API_KEY"])
    expect(kimiOverridingEnvKeys({})).toEqual([])
  })
})

describe("kimiUpdateOf", () => {
  it("sends the region's address and the window as a number", () => {
    expect(
      kimiUpdateOf(draft({ region: "china", maxContext: "131072" }))
    ).toEqual({
      mode: "apikey",
      interfaceType: "kimi",
      authType: "api_key",
      baseUrl: "https://api.moonshot.cn/v1",
      apiKey: "sk-test",
      model: "kimi-k2.7-code",
      maxContextSize: 131072,
      reasoningEnabled: false,
      alwaysThinking: false,
      supportEfforts: [],
      defaultEffort: null,
      vertexProject: null,
      vertexLocation: null,
    })
  })

  it("sends the project and no key for Vertex AI", () => {
    expect(
      kimiUpdateOf(
        draft({
          interfaceType: "vertexai",
          baseUrl: "",
          vertexProject: "p",
          vertexLocation: "global",
        })
      )
    ).toMatchObject({
      authType: null,
      apiKey: null,
      vertexProject: "p",
      vertexLocation: "global",
    })
  })

  // Levels that stay ticked behind a switch that is off aren't declared.
  it("sends the levels only with reasoning on", () => {
    const levels = {
      alwaysThinking: true,
      supportEfforts: ["low", "high"],
      defaultEffort: "high",
    }
    expect(
      kimiUpdateOf(draft({ ...levels, reasoningEnabled: true }))
    ).toMatchObject({ reasoningEnabled: true, ...levels })
    expect(
      kimiUpdateOf(draft({ ...levels, reasoningEnabled: false }))
    ).toMatchObject({
      reasoningEnabled: false,
      alwaysThinking: false,
      supportEfforts: [],
      defaultEffort: null,
    })
  })
})

describe("the levels a model offers", () => {
  it("are listed low to high, with any other one after the common ones", () => {
    expect(kimiEffortChoices(["ultra", "low"])).toEqual([
      ...KIMI_COMMON_EFFORTS,
      "ultra",
    ])
    const once = toggleKimiEffort(draft({ supportEfforts: ["high"] }), "low")
    expect(once.supportEfforts).toEqual(["low", "high"])
    expect(
      toggleKimiEffort(draft({ supportEfforts: ["high"] }), "ultra")
        .supportEfforts
    ).toEqual(["high", "ultra"])
  })

  it("take the default with them when its level goes", () => {
    const form = draft({
      supportEfforts: ["low", "high"],
      defaultEffort: "high",
    })
    expect(toggleKimiEffort(form, "high")).toEqual({
      supportEfforts: ["low"],
      defaultEffort: "",
    })
    expect(toggleKimiEffort(form, "low")).toEqual({
      supportEfforts: ["high"],
      defaultEffort: "high",
    })
  })
})
