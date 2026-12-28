import { describe, expect, it } from "vitest"

import { hermesConfigOf, hermesProvider, withHermesConfig } from "./hermes"

describe("Hermes' settings", () => {
  it("start on OpenRouter and keep the provider that is set", () => {
    expect(hermesConfigOf(null)).toMatchObject({
      provider: "openrouter",
      model: "",
      apiKey: "",
    })
    expect(
      hermesConfigOf('{"provider":"zai","model":"glm-5","apiKey":"••••a1b2"}')
    ).toMatchObject({ provider: "zai", model: "glm-5", apiKey: "••••a1b2" })
  })

  it("know what each provider asks for", () => {
    expect(hermesProvider("openrouter")?.kind).toBe("apiKey")
    expect(hermesProvider("not-one")).toBeNull()
  })

  it("show what was stored until the files are read again", () => {
    expect(
      JSON.parse(
        withHermesConfig('{"provider":"zai","model":"old"}', { model: "new" })
      )
    ).toEqual({ provider: "zai", model: "new" })
  })
})
