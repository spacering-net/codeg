import { describe, expect, it } from "vitest"

import {
  clineAuthCommand,
  clineConfigOf,
  clineConfigText,
  isClineSignInProvider,
} from "./cline"

describe("Cline's settings", () => {
  it("start on Anthropic and read a legacy openai as the compatible one", () => {
    expect(clineConfigOf(null)).toEqual({
      provider: "anthropic",
      apiKey: "",
      model: "",
      baseUrl: "",
      models: null,
    })
    expect(clineConfigOf('{"apiProvider":"openai"}').provider).toBe(
      "openai-compatible"
    )
    // One set up outside Codeg stays what it is.
    expect(clineConfigOf('{"apiProvider":"bedrock"}').provider).toBe("bedrock")
  })

  it("are written whole, without what is empty", () => {
    const stored = {
      apiProvider: "openai-compatible",
      apiKey: "••••a1b2",
      model: "qwen",
      apiBaseUrl: "https://gw.example/v1",
      models: ["qwen", "glm-5"],
    }
    const config = clineConfigOf(JSON.stringify(stored))
    expect(JSON.parse(clineConfigText(config))).toEqual(stored)
    expect(
      JSON.parse(clineConfigText({ ...config, model: " ", baseUrl: "" }))
    ).toEqual({
      apiProvider: "openai-compatible",
      apiKey: "••••a1b2",
      models: ["qwen", "glm-5"],
    })
  })

  it("send the table of models only where Cline reads it, and once it is set", () => {
    const config = clineConfigOf('{"apiProvider":"openai-compatible"}')
    expect(JSON.parse(clineConfigText(config))).not.toHaveProperty("models")
    expect(JSON.parse(clineConfigText({ ...config, models: [] }))).toEqual({
      apiProvider: "openai-compatible",
      models: [],
    })
    expect(
      JSON.parse(
        clineConfigText({ ...config, provider: "gemini", models: ["x"] })
      )
    ).toEqual({ apiProvider: "gemini" })
  })

  it("name the command for the providers Cline signs in to itself", () => {
    expect(isClineSignInProvider("cline-pass")).toBe(true)
    expect(isClineSignInProvider("anthropic")).toBe(false)
    expect(clineAuthCommand("openai-codex")).toBe("cline auth openai-codex")
  })
})
