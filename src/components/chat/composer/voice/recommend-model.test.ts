import { describe, expect, it } from "vitest"

import type { VoiceModel } from "@/lib/voice/types"

import { recommendModel } from "./recommend-model"

const NANO = "cohere-transcribe-2-nano-q8"
const QWEN = "qwen3-asr-0.6b-q8"

const models = [QWEN, NANO, "sense-voice"].map(
  (id) => ({ id }) as unknown as VoiceModel
)

describe("recommendModel", () => {
  it.each([
    ["zh-CN", true, QWEN],
    ["zh-TW", true, QWEN],
    // Too slow without a graphics card.
    ["zh-CN", false, NANO],
    ["en", true, NANO],
    ["ja", false, NANO],
  ])("%s, graphics card: %s", (locale, gpuExpected, id) => {
    expect(recommendModel({ gpuExpected, models }, locale)).toBe(id)
  })

  it("takes the first there is when the wanted one is not offered", () => {
    const status = { gpuExpected: false, models: [models[2]] }
    expect(recommendModel(status, "en")).toBe("sense-voice")
    expect(recommendModel({ gpuExpected: false, models: [] }, "en")).toBeNull()
  })
})
