import { describe, expect, it } from "vitest"

import {
  antigravityKeyMethodOf,
  antigravityKeysChange,
  antigravityKeysMissing,
  antigravityKeysOf,
  antigravityUsesCredits,
  type AntigravityKeys,
} from "./antigravity"

const stored = (env: Record<string, string>, config: string | null = null) => ({
  env,
  config_json: config,
})
const keys = (more: Partial<AntigravityKeys> = {}): AntigravityKeys => ({
  method: "gemini-api-key",
  geminiKey: "",
  googleKey: "",
  project: "",
  location: "",
  ...more,
})

describe("Antigravity's Google keys", () => {
  it("are used only where the method says so", () => {
    expect(antigravityKeyMethodOf(stored({}))).toBeNull()
    expect(
      antigravityKeyMethodOf(stored({ AGY_AUTH_METHOD: "oauth-personal" }))
    ).toBeNull()
    expect(
      antigravityKeyMethodOf(stored({ AGY_AUTH_METHOD: "agent-platform" }))
    ).toBe("agent-platform")
    // A key alone isn't one either: the sign-in is used.
    expect(antigravityKeyMethodOf(stored({ GEMINI_API_KEY: "k" }))).toBeNull()
    expect(antigravityKeysOf(stored({ GEMINI_API_KEY: "k" }))).toEqual(
      keys({ geminiKey: "k" })
    )
  })

  it("are what the CLI refuses to start without", () => {
    expect(antigravityKeysMissing(keys())).toBe("missingGeminiApiKey")
    expect(antigravityKeysMissing(keys({ geminiKey: "k" }))).toBeNull()
    const platform = { method: "agent-platform", geminiKey: "k" } as const
    expect(antigravityKeysMissing(keys(platform))).toBe(
      "missingAgentPlatformConfig"
    )
    expect(antigravityKeysMissing(keys({ ...platform, project: "p" }))).toBe(
      "missingAgentPlatformConfig"
    )
    expect(
      antigravityKeysMissing(
        keys({ ...platform, project: "p", location: "global" })
      )
    ).toBeNull()
    expect(
      antigravityKeysMissing(keys({ ...platform, googleKey: "g" }))
    ).toBeNull()
  })

  it("leave nothing of the method that isn't used", () => {
    const all = keys({
      geminiKey: "k",
      googleKey: "g",
      project: "p",
      location: "global",
    })
    expect(antigravityKeysChange(all)).toEqual({
      AGY_AUTH_METHOD: "gemini-api-key",
      GEMINI_API_KEY: "k",
      GOOGLE_API_KEY: null,
      GOOGLE_CLOUD_PROJECT: null,
      GOOGLE_CLOUD_LOCATION: null,
    })
    // With a Google API key the CLI ignores the project and location.
    expect(
      antigravityKeysChange({ ...all, method: "agent-platform" })
    ).toMatchObject({
      AGY_AUTH_METHOD: "agent-platform",
      GEMINI_API_KEY: null,
      GOOGLE_API_KEY: "g",
      GOOGLE_CLOUD_PROJECT: null,
    })
    expect(
      antigravityKeysChange({ ...all, method: "agent-platform", googleKey: "" })
    ).toMatchObject({
      GOOGLE_CLOUD_PROJECT: "p",
      GOOGLE_CLOUD_LOCATION: "global",
    })
  })
})

it("pays with AI credits only for a literal true in the CLI's settings", () => {
  expect(antigravityUsesCredits(stored({}, '{"useG1Credits":true}'))).toBe(true)
  expect(antigravityUsesCredits(stored({}, '{"useG1Credits":"true"}'))).toBe(
    false
  )
  expect(antigravityUsesCredits(stored({}))).toBe(false)
})
