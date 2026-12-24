import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const api = vi.hoisted(() => ({
  voiceStart: vi.fn(),
  voiceAppend: vi.fn(),
  voiceFinish: vi.fn(),
  voiceCancel: vi.fn(),
  voicePolishPrepare: vi.fn(),
  voicePolish: vi.fn(),
}))
vi.mock("@/lib/voice/api", () => api)
const mic = vi.hoisted(() => ({
  start: vi.fn(),
  stop: vi.fn(),
  cancel: vi.fn(),
  limit: null as null | (() => void),
}))
vi.mock("@/lib/voice/capture", () => ({
  MicError: class MicError extends Error {
    constructor(readonly problem: string) {
      super(problem)
    }
  },
  createVoiceCapture: () => ({
    start: mic.start,
    stop: mic.stop,
    cancel: mic.cancel,
    onInterrupted: () => () => {},
    onLimit: (cb: () => void) => {
      mic.limit = cb
      return () => {}
    },
  }),
}))
const text = vi.hoisted(() => ({ cleanTranscript: vi.fn() }))
vi.mock("@/lib/voice/text", () => text)
vi.mock("@/lib/voice/store", () => ({ refreshVoice: vi.fn(async () => {}) }))

import { MAX_CHUNK_SAMPLES, type VoiceSettings } from "@/lib/voice/types"

import { startTryIt, TRY_SECONDS, wavBlob, type TryItState } from "./try-it"

function settings(polish: boolean): VoiceSettings {
  return {
    enabled: true,
    engine: "local",
    local: { modelId: "nano", gpu: true, idleMinutes: 15 },
    cloud: { providerId: null, model: "" },
    language: null,
    removeFillers: true,
    terms: [],
    polish: {
      enabled: polish,
      agent: {
        agent_type: "codex",
        agent_options: { mode_id: null, config_values: {} },
        label_snapshot: { agent: "Codex", mode: null, options: [] },
      },
      instructions: "",
      consentedAgent: "codex",
    },
  }
}

function begin(polish = false) {
  const states: TryItState[] = []
  const trial = startTryIt({
    settings: () => settings(polish),
    uiLocale: "en",
    onChange: (state) => states.push(state),
  })
  return { trial, latest: () => states[states.length - 1] }
}

const PCM = new Int16Array(MAX_CHUNK_SAMPLES + 100).fill(500)

beforeEach(() => {
  vi.useFakeTimers()
  for (const fn of Object.values(api)) fn.mockReset()
  mic.start.mockReset().mockResolvedValue({ label: "Mic", fellBack: false })
  mic.stop
    .mockReset()
    .mockResolvedValue({ pcm: PCM, interrupted: false, silent: false })
  mic.cancel.mockReset()
  text.cleanTranscript
    .mockReset()
    .mockImplementation(async (raw: string, options: { polished?: boolean }) =>
      options.polished ? `${raw}+` : `clean ${raw}`
    )
  api.voiceStart.mockResolvedValue({ sessionId: "s1", live: true })
  api.voiceAppend.mockImplementation(
    async ({ offset }: { offset: number }, pcm: Int16Array) => ({
      expectedOffset: offset + pcm.length,
      partial: null,
    })
  )
  api.voiceFinish.mockResolvedValue({ text: "um hello", language: "en" })
  api.voiceCancel.mockResolvedValue(undefined)
  api.voicePolishPrepare.mockResolvedValue({ polishId: "p1" })
  api.voicePolish.mockResolvedValue({ text: "Hello." })
  URL.createObjectURL = vi.fn(() => "blob:take")
  URL.revokeObjectURL = vi.fn()
})
afterEach(() => {
  vi.useRealTimers()
})

const settle = () => vi.advanceTimersByTimeAsync(0)

describe("startTryIt", () => {
  it("records, then shows what each step makes of it", async () => {
    const { trial, latest } = begin(true)
    expect(latest().phase).toBe("starting")
    await settle()
    expect(latest().phase).toBe("recording")
    trial.stop()
    await settle()

    const done = latest()
    expect(done.phase).toBe("done")
    expect(done.audioUrl).toBe("blob:take")
    expect(done.steps.recognized).toMatchObject({ text: "um hello" })
    expect(done.steps.cleaned).toMatchObject({ text: "clean um hello" })
    expect(done.steps.polished).toMatchObject({ text: "Hello.+" })
    // In pieces the backend takes, in order.
    expect(api.voiceAppend.mock.calls.map(([at]) => at.offset)).toEqual([
      0,
      MAX_CHUNK_SAMPLES,
    ])
    expect(api.voiceFinish).toHaveBeenCalledWith({
      sessionId: "s1",
      totalSamples: PCM.length,
    })
    expect(api.voicePolish).toHaveBeenCalledWith({
      polishId: "p1",
      text: "clean um hello",
      before: "",
      after: "",
    })
    expect(api.voiceCancel).not.toHaveBeenCalled()
  })

  it("ends by itself after ten seconds", async () => {
    const { latest } = begin()
    await settle()
    await vi.advanceTimersByTimeAsync(3_200)
    expect(latest()).toMatchObject({ phase: "recording", seconds: 3 })
    await vi.advanceTimersByTimeAsync(TRY_SECONDS * 1000)
    await settle()
    expect(mic.stop).toHaveBeenCalledTimes(1)
    expect(latest().phase).toBe("done")
    expect(latest().steps.polished).toEqual({ state: "off" })
    expect(api.voicePolishPrepare).not.toHaveBeenCalled()
  })

  it("plays a silent recording back, but does not recognize it", async () => {
    mic.stop.mockResolvedValue({ pcm: PCM, interrupted: false, silent: true })
    const { latest } = begin()
    await settle()
    mic.limit?.()
    await settle()
    expect(latest()).toMatchObject({
      phase: "done",
      audioUrl: "blob:take",
      error: { problem: "mic_silent" },
    })
    expect(api.voiceStart).not.toHaveBeenCalled()
  })

  it("says why the microphone did not start", async () => {
    const denied = new Error("denied")
    mic.start.mockRejectedValue(denied)
    const { latest } = begin()
    await settle()
    expect(latest()).toMatchObject({ phase: "done", error: denied })
  })

  it("stops at a recognition that failed and lets the agent go", async () => {
    const error = new Error("no model")
    api.voiceFinish.mockRejectedValue(error)
    const { trial, latest } = begin(true)
    await settle()
    trial.stop()
    await settle()
    expect(latest().phase).toBe("done")
    expect(latest().steps).toEqual({
      recognized: { state: "failed", error },
      cleaned: null,
      polished: null,
    })
    expect(api.voiceCancel).toHaveBeenCalledWith("s1")
    expect(api.voiceCancel).toHaveBeenCalledWith("p1")
    expect(api.voicePolish).not.toHaveBeenCalled()
  })

  it("does not take a recording made for this machine to the cloud", async () => {
    api.voiceStart.mockResolvedValue({ sessionId: "s1", live: false })
    const { trial, latest } = begin()
    await settle()
    trial.stop()
    await settle()
    expect(latest().steps.recognized).toMatchObject({ state: "failed" })
    expect(api.voiceAppend).not.toHaveBeenCalled()
    expect(api.voiceCancel).toHaveBeenCalledWith("s1")
  })

  it("keeps the earlier results when polishing fails", async () => {
    const error = new Error("timed out")
    api.voicePolish.mockRejectedValue(error)
    const { trial, latest } = begin(true)
    await settle()
    trial.stop()
    await settle()
    expect(latest().steps.cleaned).toMatchObject({ state: "done" })
    expect(latest().steps.polished).toEqual({ state: "failed", error })
  })

  it("lets go of everything when it is disposed of", async () => {
    api.voiceFinish.mockReturnValue(new Promise(() => {}))
    const { trial, latest } = begin()
    await settle()
    trial.stop()
    await settle()
    expect(latest().steps.recognized).toEqual({ state: "running" })
    trial.dispose()
    expect(mic.cancel).toHaveBeenCalled()
    expect(api.voiceCancel).toHaveBeenCalledWith("s1")
    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:take")
  })
})

describe("wavBlob", () => {
  it("is a header and the samples", () => {
    const blob = wavBlob(new Int16Array([1, -2, 3]))
    expect(blob.type).toBe("audio/wav")
    expect(blob.size).toBe(44 + 6)
  })
})
