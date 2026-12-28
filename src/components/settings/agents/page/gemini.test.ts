import { describe, expect, it } from "vitest"

import {
  geminiModelChange,
  geminiModelOf,
  geminiVertexChange,
  geminiVertexConfigured,
  geminiVertexOf,
  type GeminiVertex,
} from "./gemini"

const stored = (env: Record<string, string>, config: object | null = null) => ({
  env,
  config_json: config && JSON.stringify(config),
})
/** `security.auth.selectedType` of settings.json. */
const selects = (selectedType: string | null) => ({
  security: { auth: { selectedType } },
})

describe("Gemini's model", () => {
  it("is the variable, which settings.json may hold too", () => {
    expect(geminiModelOf(stored({ GEMINI_MODEL: "gemini-3-pro" }))).toBe(
      "gemini-3-pro"
    )
    expect(
      geminiModelOf(
        stored({ GEMINI_MODEL: "old" }, { env: { GEMINI_MODEL: "new" } })
      )
    ).toBe("new")
  })

  // The file's own model wins over the variable.
  it("takes the file's own one out when another is picked", () => {
    expect(geminiModelChange(stored({}), "gemini-3-pro")).toEqual({
      env: { GEMINI_MODEL: "gemini-3-pro" },
    })
    expect(
      geminiModelChange(stored({}, { model: "x", theme: "dark" }), "")
    ).toEqual({ env: { GEMINI_MODEL: null }, config: { model: null } })
  })
})

describe("Vertex AI", () => {
  it("is told apart by the credentials there are", () => {
    expect(geminiVertexOf(stored({})).mode).toBe("vertex_adc")
    expect(
      geminiVertexOf(stored({ GOOGLE_APPLICATION_CREDENTIALS: "/key.json" }))
        .mode
    ).toBe("vertex_service_account")
    expect(
      geminiVertexOf(
        stored({
          GOOGLE_API_KEY: "••••a1b2",
          GOOGLE_APPLICATION_CREDENTIALS: "/key.json",
        })
      ).mode
    ).toBe("vertex_api_key")
    // The name older versions read.
    expect(
      geminiVertexOf(stored({ GOOGLE_CLOUD_PROJECT_ID: "p" })).project
    ).toBe("p")
  })

  it("is there once anything of it is set, or it is chosen in the file", () => {
    const configured = (env: Record<string, string>, config?: object) =>
      geminiVertexConfigured(stored(env, config))
    expect(configured({})).toBe(false)
    expect(configured({ GOOGLE_CLOUD_LOCATION: "global" })).toBe(false)
    expect(configured({ GOOGLE_CLOUD_PROJECT: "p" })).toBe(true)
    expect(configured({}, selects("vertex-ai"))).toBe(true)
    expect(configured({}, selects("oauth-personal"))).toBe(false)
  })

  // Gemini CLI takes the first way it finds: what is left of another one
  // would be used instead. Without the choice in settings.json it doesn't
  // look at any of this.
  it("keeps what its way needs, takes out the others and is chosen", () => {
    const form: GeminiVertex = {
      mode: "vertex_service_account",
      project: "p",
      location: "",
      credentials: "/key.json",
      apiKey: "left-over",
    }
    expect(geminiVertexChange(stored({}), form)).toEqual({
      env: {
        GOOGLE_GEMINI_BASE_URL: null,
        GEMINI_BASE_URL: null,
        GEMINI_API_KEY: null,
        GOOGLE_GEMINI_API_KEY: null,
        GOOGLE_CLOUD_PROJECT_ID: null,
        GOOGLE_CLOUD_PROJECT: "p",
        GOOGLE_CLOUD_LOCATION: null,
        GOOGLE_APPLICATION_CREDENTIALS: "/key.json",
        GOOGLE_API_KEY: null,
      },
      config: selects("vertex-ai"),
    })
  })

  it("goes without touching the others, or a sign-in chosen since", () => {
    const env = {
      GOOGLE_CLOUD_PROJECT_ID: null,
      GOOGLE_CLOUD_PROJECT: null,
      GOOGLE_CLOUD_LOCATION: null,
      GOOGLE_APPLICATION_CREDENTIALS: null,
      GOOGLE_API_KEY: null,
    }
    expect(geminiVertexChange(stored({}, selects("vertex-ai")), null)).toEqual({
      env,
      config: selects(null),
    })
    expect(
      geminiVertexChange(stored({}, selects("oauth-personal")), null)
    ).toEqual({ env })
  })
})
