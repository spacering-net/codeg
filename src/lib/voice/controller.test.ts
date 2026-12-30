import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { FakeBackend as Backend } from "./test-fakes"

const h = vi.hoisted(() => ({
  backend: null as unknown as Backend,
  micProblem: null as string | null,
  phone: false,
  clean: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  getShellTransport: () => ({}),
  isDesktop: () => false,
}))
vi.mock("@/lib/mobile-ui", () => ({
  isMobileShell: () => h.phone,
  looksLikeTouchDevice: () => false,
}))
vi.mock("./api", async (original) => {
  type Api = Backend["api"]
  const names = [
    "voiceGetSettings",
    "voiceGetStatus",
    "voicePrepare",
    "voiceStart",
    "voiceAppend",
    "voiceFinish",
    "voiceCancel",
    "voicePolishPrepare",
    "voicePolish",
    "onVoiceModel",
    "onVoiceSettings",
  ] satisfies (keyof Api)[]
  const fakes = names.map((name) => [
    name,
    (...args: unknown[]) =>
      (h.backend.api[name] as unknown as (...args: unknown[]) => unknown)(
        ...args
      ),
  ])
  return {
    ...(await original<typeof import("./api")>()),
    ...Object.fromEntries(fakes),
  }
})
vi.mock("./capture", async () => {
  const { FakeCapture, FakeMicError } = await import("./test-fakes")
  return {
    createVoiceCapture: () => new FakeCapture(),
    MicError: FakeMicError,
    micProblemNow: () => h.micProblem,
  }
})
vi.mock("./text", () => ({ cleanTranscript: h.clean }))

import {
  DictationSlot,
  resetVoiceControllerForTests,
  type DictationRequest,
} from "./controller"
import { resetVoiceStoreForTests, useVoiceStore } from "./store"
import {
  deferred,
  FakeBackend,
  FakeCapture,
  fakeSettings,
  voiceError,
} from "./test-fakes"
import {
  MAX_CHUNK_SAMPLES,
  SAMPLE_RATE,
  type VoicePartial,
  type VoiceTranscript,
} from "./types"

/** Lets everything that waits for nothing happen, then `ms` pass. */
const pass = (ms = 0) => vi.advanceTimersByTimeAsync(ms)

function compose() {
  const slot = new DictationSlot()
  const delivered: string[] = []
  const request = {
    uiLocale: "en",
    hints: ["codeg"],
    folderPath: "/work/codeg",
    context: vi.fn(() => ({ before: "before", after: "after" })),
    deliver: vi.fn<DictationRequest["deliver"]>(async (text) => {
      delivered.push(text)
      return true
    }),
    notice: vi.fn<DictationRequest["notice"]>(),
    failedAway: vi.fn<DictationRequest["failedAway"]>(),
    needsSetup: vi.fn(),
    release: vi.fn(),
  } satisfies DictationRequest
  return { slot, request, delivered, phase: () => slot.getState().phase }
}

/** A composer that is recording. */
async function recording(seconds = 2) {
  const composer = compose()
  composer.slot.start(composer.request)
  const mic = FakeCapture.last
  mic.open()
  await pass()
  mic.hear(seconds)
  await pass()
  return { ...composer, mic }
}

const wholeRecording = (seconds: number) =>
  Array.from({ length: seconds * SAMPLE_RATE }, (_, i) => i % 30_000)

function polishOn() {
  const { polish } = fakeSettings()
  useVoiceStore.setState({
    settings: fakeSettings({ polish: { ...polish, enabled: true } }),
  })
}

let hidden = false

beforeEach(() => {
  vi.useFakeTimers()
  h.backend = new FakeBackend()
  h.micProblem = null
  h.phone = false
  h.clean.mockReset().mockImplementation(async (text: string) => text)
  hidden = false
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => (hidden ? "hidden" : "visible"),
  })
  FakeCapture.all = []
  resetVoiceControllerForTests()
  resetVoiceStoreForTests()
  useVoiceStore.setState({
    settings: h.backend.settings,
    status: h.backend.status,
  })
})

afterEach(() => {
  vi.useRealTimers()
  Reflect.deleteProperty(document, "visibilityState")
})

describe("a dictation", () => {
  it("sends the audio while it comes in, and inserts the text", async () => {
    const { slot, mic, delivered, request, phase } = await recording(2)
    expect(h.backend.starts).toEqual([
      { clientId: expect.any(String), hints: ["codeg"] },
    ])
    expect(h.backend.sessions.get("s1")).toHaveLength(2 * SAMPLE_RATE)

    mic.hear(0.5)
    await pass()
    expect(h.backend.pieces).toHaveLength(1)
    slot.finish()
    expect(phase()).toBe("transcribing")
    await pass()
    expect(h.backend.sessions.get("s1")).toEqual(wholeRecording(2.5))
    expect(delivered).toEqual(["hello world"])
    expect(phase()).toBe("idle")
    expect(request.release).toHaveBeenCalled()
    expect(h.backend.cancelled).toEqual([])
    expect(h.clean).toHaveBeenCalledWith(
      "hello world",
      expect.objectContaining({ language: "en", modelId: "nano" })
    )
  })

  it("begins to record before the backend answers", async () => {
    h.backend.offline = true
    const { slot, request, phase } = compose()
    slot.start(request)
    FakeCapture.last.open()
    await pass()
    expect(phase()).toBe("recording")
    slot.discard()
  })

  it("shows what was heard while recording, from a live engine only", async () => {
    const live = await recording(1)
    expect(live.slot.getState().partial).toEqual<VoicePartial>({
      stable: `${SAMPLE_RATE}`,
      tail: "",
    })
    live.slot.finish()
    expect(live.slot.getState().partial).toBeNull()
    await pass()

    h.backend.live = false
    const slow = await recording(1)
    expect(slow.slot.getState().partial).toBeNull()
  })

  it("closes at once a microphone that opens after the stop", async () => {
    const { slot, request, phase } = compose()
    slot.start(request)
    slot.finish()
    expect(phase()).toBe("starting")
    expect(FakeCapture.last.stopped).toBe(false)
    FakeCapture.last.open()
    await pass()
    expect(FakeCapture.last.stopped).toBe(true)
    expect(phase()).toBe("idle")
  })

  it("throws a recording away", async () => {
    const { slot, mic, phase, delivered } = await recording()
    slot.discard()
    await pass()
    expect(phase()).toBe("idle")
    expect(mic.cancelled).toBe(true)
    expect(h.backend.cancelled).toEqual(["s1"])
    expect(delivered).toEqual([])
  })

  it("drops the text of a recognition that was cancelled", async () => {
    const answer = deferred<VoiceTranscript>()
    h.backend.recognize = () => answer.promise
    const { slot, request, delivered, phase } = await recording()
    slot.finish()
    await pass()
    slot.discard()
    expect(phase()).toBe("idle")
    await pass()
    expect(h.backend.cancelled).toEqual(["s1"])

    slot.start(request)
    FakeCapture.last.open()
    await pass()
    answer.resolve({ text: "too late", language: null })
    await pass()
    expect(phase()).toBe("recording")
    expect(delivered).toEqual([])
  })

  it("does not recognize silence", async () => {
    const { slot, mic, request, phase } = await recording()
    mic.result = { silent: true }
    mic.reachLimit("silence")
    await pass()
    expect(phase()).toBe("idle")
    expect(h.backend.finishes).toEqual([])
    expect(h.backend.cancelled).toEqual(["s1"])
    expect(request.notice.mock.calls).toEqual([[{ kind: "silent" }]])
    expect(slot.canStart()).toBe(true)
  })

  it("ends at the longest recording and says so", async () => {
    const { mic, request, delivered } = await recording()
    mic.reachLimit("max_length")
    await pass()
    expect(delivered).toEqual(["hello world"])
    expect(request.notice).toHaveBeenCalledWith({
      kind: "limit",
      limit: "max_length",
    })
  })

  it("keeps what was recorded when the microphone is lost", async () => {
    const { mic, request, delivered } = await recording()
    mic.loseDevice()
    await pass()
    expect(delivered).toEqual(["hello world"])
    expect(request.notice).toHaveBeenCalledWith({ kind: "interrupted" })
  })
})

describe("what stops one from starting", () => {
  it("is the page having no microphone", () => {
    h.micProblem = "mic_insecure"
    const { slot, request } = compose()
    slot.start(request)
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "mic_insecure",
      canRetry: false,
    })
    expect(FakeCapture.all).toEqual([])
  })

  it("is the microphone being refused", async () => {
    const { slot, request } = compose()
    slot.start(request)
    FakeCapture.last.refuse("mic_denied")
    await pass()
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "mic_denied",
      canRetry: false,
    })
    expect(h.backend.sessions.size).toBe(0)
    slot.start(request)
    expect(slot.getState().phase).toBe("starting")
  })

  it("is an engine that is not set up", async () => {
    h.backend.refusal = "not_configured"
    const { slot, request, phase } = compose()
    slot.start(request)
    await pass()
    expect(FakeCapture.last.cancelled).toBe(true)
    expect(phase()).toBe("idle")
    expect(request.needsSetup).toHaveBeenCalledOnce()
  })

  it("keeps what was said by the time the engine turns out missing", async () => {
    h.backend.offline = true
    const { slot, request } = await recording(2)
    h.backend.refusal = "model_missing"
    h.backend.offline = false
    await pass(10_000)
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "model_missing",
      canRetry: true,
    })
    expect(request.needsSetup).not.toHaveBeenCalled()
  })

  it("is a model that does not load, keeping what was said", async () => {
    const loading = deferred()
    h.backend.prepare = () => loading.promise
    const { slot, mic } = await recording()
    loading.reject(voiceError("out_of_memory"))
    await pass()
    expect(mic.cancelled).toBe(true)
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "out_of_memory",
      canRetry: true,
    })
  })
})

describe("the connection", () => {
  it("sends again from where the backend misses a piece", async () => {
    const { slot, mic, delivered } = await recording(2)
    h.backend.sessions.set("s1", wholeRecording(0.5))
    mic.hear(1)
    await pass(1_000)
    expect(h.backend.pieces.map((p) => p.offset)).toEqual([
      0,
      2 * SAMPLE_RATE,
      0.5 * SAMPLE_RATE,
    ])
    slot.finish()
    await pass()
    expect(h.backend.sessions.get("s1")).toEqual(wholeRecording(3))
    expect(delivered).toEqual(["hello world"])
  })

  it("begins again with all the audio when the server forgot it", async () => {
    const { slot, mic, delivered } = await recording(2)
    h.backend.sessions.clear()
    mic.hear(1)
    await pass(1_000)
    expect(h.backend.sessions.get("s2")).toEqual(wholeRecording(3))
    h.backend.sessions.clear()
    slot.finish()
    await pass(1_000)
    expect(h.backend.sessions.get("s3")).toEqual(wholeRecording(3))
    expect(delivered).toEqual(["hello world"])
  })

  it("records on without it and catches up", async () => {
    const { slot, mic, phase, delivered } = await recording(1)
    h.backend.offline = true
    for (let i = 0; i < 12; i++) {
      mic.hear(1)
      await pass(1_000)
    }
    expect(phase()).toBe("recording")
    h.backend.offline = false
    await pass(8_000)
    expect(h.backend.sessions.get("s1")).toEqual(wholeRecording(13))
    for (const { length } of h.backend.pieces) {
      expect(length).toBeLessThanOrEqual(MAX_CHUNK_SAMPLES)
    }
    slot.finish()
    await pass()
    expect(delivered).toEqual(["hello world"])
  })

  it("asks the same recording again after it broke off at the end", async () => {
    const { slot, delivered } = await recording(2)
    h.backend.offline = true
    slot.finish()
    await pass(60_000)
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "network",
      canRetry: true,
    })
    expect(h.backend.cancelled).toEqual([])

    h.backend.offline = false
    slot.retry()
    expect(slot.getState().phase).toBe("transcribing")
    await pass()
    expect(h.backend.starts).toHaveLength(1)
    expect(delivered).toEqual(["hello world"])
  })

  it("does not take a recording begun on this machine to the cloud", async () => {
    const { slot, delivered } = await recording(2)
    h.backend.sessions.clear()
    h.backend.live = false
    slot.finish()
    await pass(1_000)
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "now_cloud",
      canRetry: true,
    })
    expect(h.backend.sessions.get("s2") ?? []).toEqual([])
    slot.retry()
    await pass()
    expect(h.backend.sessions.get("s3")).toEqual(wholeRecording(2))
    expect(delivered).toEqual(["hello world"])
  })

  it("retries a failed recognition as a new recording", async () => {
    h.backend.recognize = () => Promise.reject(voiceError("engine_failed"))
    const { slot, delivered } = await recording(2)
    slot.finish()
    await pass()
    expect(slot.getState()).toMatchObject({
      phase: "error",
      problem: "engine_failed",
      canRetry: true,
    })
    h.backend.recognize = () =>
      Promise.resolve({ text: "second try", language: null })
    slot.retry()
    await pass()
    expect(h.backend.cancelled).toEqual(["s1"])
    expect(h.backend.sessions.get("s2")).toEqual(wholeRecording(2))
    expect(delivered).toEqual(["second try"])
  })
})

describe("polishing", () => {
  beforeEach(polishOn)

  it("starts the agent with the end of the recording", async () => {
    const answer = deferred<VoiceTranscript>()
    h.backend.recognize = () => answer.promise
    const { slot, delivered, phase } = await recording()
    expect(h.backend.polishesPrepared).toEqual([])
    slot.finish()
    await pass()
    expect(h.backend.polishesPrepared).toEqual(["/work/codeg"])
    expect(phase()).toBe("transcribing")
    answer.resolve({ text: "hello world", language: "en" })
    await pass()
    expect(h.backend.polishes).toEqual([
      { polishId: "p1", text: "hello world", before: "before", after: "after" },
    ])
    expect(h.clean).toHaveBeenLastCalledWith(
      "Hello, world.",
      expect.objectContaining({ polished: true })
    )
    expect(delivered).toEqual(["Hello, world."])
  })

  it("inserts the words as they were when it is skipped", async () => {
    const answer = deferred<{ text: string }>()
    h.backend.polish = () => answer.promise
    const { slot, delivered, request, phase } = await recording()
    slot.finish()
    await pass()
    expect(phase()).toBe("polishing")
    slot.discard()
    await pass()
    expect(phase()).toBe("idle")
    expect(h.backend.cancelled).toEqual(["p1"])
    answer.resolve({ text: "too late" })
    await pass()
    expect(delivered).toEqual(["hello world"])
    expect(request.notice).not.toHaveBeenCalled()
  })

  it.each([
    ["timed_out", true],
    ["polish_failed", false],
  ] as const)("inserts them when it ends in %s", async (code, timedOut) => {
    h.backend.polish = () => Promise.reject(voiceError(code))
    const { slot, delivered, request } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    await pass()
    expect(delivered).toEqual(["hello world"])
    expect(request.notice.mock.calls).toEqual([
      [{ kind: "polishFailed", timedOut }],
    ])
    expect(send).toHaveBeenCalledOnce()
  })

  it("lets the agent go when there is nothing to polish", async () => {
    const { slot, mic } = await recording()
    mic.result = { silent: true }
    slot.finish()
    await pass()
    expect(h.backend.polishes).toEqual([])
    expect(h.backend.cancelled).toContain("p1")
  })
})

describe("a send that waits", () => {
  it("goes once, as it was first pressed, when the text is in", async () => {
    const { slot, request, phase } = await recording()
    const first = vi.fn(() => expect(phase()).toBe("idle"))
    const second = vi.fn()
    expect(slot.sendWhenDone(first)).toBe(true)
    expect(slot.getState()).toMatchObject({
      phase: "transcribing",
      sendPending: true,
    })
    expect(slot.sendWhenDone(second)).toBe(true)
    expect(first).not.toHaveBeenCalled()
    await pass()
    expect(request.deliver).toHaveBeenCalledOnce()
    expect(first).toHaveBeenCalledOnce()
    expect(second).not.toHaveBeenCalled()
  })

  it("is not taken when nothing is under way", async () => {
    const { slot } = compose()
    expect(slot.sendWhenDone(vi.fn())).toBe(false)
  })

  it("is taken while the microphone still opens", async () => {
    const { slot, request } = compose()
    slot.start(request)
    const send = vi.fn()
    expect(slot.sendWhenDone(send)).toBe(true)
    FakeCapture.last.open()
    await pass()
    expect(send).toHaveBeenCalledOnce()
  })

  it("does not go without words", async () => {
    h.backend.recognize = () => Promise.resolve({ text: " ", language: null })
    const { slot, request } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    await pass()
    expect(send).not.toHaveBeenCalled()
    expect(request.notice.mock.calls).toEqual([[{ kind: "silent" }]])
  })

  it("does not go after a failure, nor after its retry", async () => {
    h.backend.recognize = () => Promise.reject(voiceError("engine_failed"))
    const { slot, delivered } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    await pass()
    expect(slot.getState().sendPending).toBe(false)
    h.backend.recognize = () => Promise.resolve({ text: "ok", language: null })
    slot.retry()
    await pass()
    expect(delivered).toEqual(["ok"])
    expect(send).not.toHaveBeenCalled()
  })

  it("does not go when the microphone was away in between", async () => {
    const { slot, mic, request } = await recording()
    mic.result = { interrupted: true }
    const send = vi.fn()
    slot.sendWhenDone(send)
    await pass()
    expect(send).not.toHaveBeenCalled()
    expect(request.notice.mock.calls).toEqual([
      [{ kind: "interrupted" }],
      [{ kind: "notSent" }],
    ])
  })

  it("does not go when a part was not recognized", async () => {
    h.backend.recognize = () =>
      Promise.resolve({ text: "hello", language: null, cutShort: true })
    const { slot, request } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    await pass()
    expect(send).not.toHaveBeenCalled()
    expect(request.notice.mock.calls).toEqual([
      [{ kind: "cutShort" }],
      [{ kind: "notSent" }],
    ])
  })

  it("does not go when the text found no editor", async () => {
    const { slot, request } = await recording()
    request.deliver.mockResolvedValue(false)
    const send = vi.fn()
    slot.sendWhenDone(send)
    await pass()
    expect(send).not.toHaveBeenCalled()
  })

  it("does not go when the person left", async () => {
    const { slot, request } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    slot.leave()
    await pass()
    expect(request.deliver).toHaveBeenCalledWith("hello world", true)
    expect(send).not.toHaveBeenCalled()
    expect(request.notice).toHaveBeenCalledWith({ kind: "notSent" })
  })
})

describe("two composers", () => {
  it("the second ends the first, and both get their text", async () => {
    const answer = deferred<VoiceTranscript>()
    h.backend.recognize = () => answer.promise
    const first = await recording()
    const lastWord = deferred()
    first.mic.lastWord = lastWord.promise

    const second = compose()
    second.slot.start(second.request)
    expect(first.phase()).toBe("transcribing")
    // One microphone at a time.
    expect(FakeCapture.all).toHaveLength(1)
    lastWord.resolve()
    await pass()
    expect(FakeCapture.all).toHaveLength(2)
    FakeCapture.last.open()
    await pass()
    FakeCapture.last.hear(1)
    await pass()
    // A new one would end the first one's on the backend.
    expect(h.backend.starts).toHaveLength(1)

    h.backend.recognize = () =>
      Promise.resolve({ text: "second", language: null })
    answer.resolve({ text: "first", language: null })
    await pass()
    expect(first.delivered).toEqual(["first"])
    expect(second.phase()).toBe("recording")
    second.slot.finish()
    await pass()
    expect(second.delivered).toEqual(["second"])
  })

  it("the second takes over from one that has not begun yet", async () => {
    const first = compose()
    first.slot.start(first.request)
    const second = compose()
    second.slot.start(second.request)
    expect(FakeCapture.all[0].cancelled).toBe(true)
    expect(first.phase()).toBe("idle")
    FakeCapture.last.open()
    await pass()
    expect(second.phase()).toBe("recording")
  })
})

describe("leaving", () => {
  it("ends the recording, with the text around it as it was", async () => {
    polishOn()
    const { slot, request, phase } = await recording()
    slot.leave()
    expect(phase()).toBe("idle")
    expect(request.release).toHaveBeenCalled()
    request.context.mockReturnValue({ before: "", after: "" })
    await pass()
    expect(h.backend.polishes[0]).toMatchObject({ before: "before" })
    expect(request.deliver).toHaveBeenCalledWith("Hello, world.", true)
  })

  it("throws away one that has not begun yet", async () => {
    const { slot, request } = compose()
    slot.start(request)
    slot.leave()
    expect(FakeCapture.last.cancelled).toBe(true)
    await pass()
    expect(request.failedAway).not.toHaveBeenCalled()
  })

  it("reports a failure with a way to try again", async () => {
    h.backend.recognize = () => Promise.reject(voiceError("engine_failed"))
    const { slot, request, delivered } = await recording()
    slot.leave()
    await pass()
    expect(request.failedAway).toHaveBeenCalledWith("engine_failed", {
      retry: expect.any(Function),
      discard: expect.any(Function),
    })
    h.backend.recognize = () => Promise.resolve({ text: "ok", language: null })
    request.failedAway.mock.calls[0][1]?.retry()
    await pass()
    expect(delivered).toEqual(["ok"])
  })
})

describe("stepping aside", () => {
  it("ends the recording, and the text still goes to its editor", async () => {
    const { slot, request, phase } = await recording()
    slot.stepAside()
    expect(phase()).toBe("transcribing")
    expect(request.release).not.toHaveBeenCalled()
    await pass()
    expect(request.deliver).toHaveBeenCalledWith("hello world", false)
    expect(request.notice).not.toHaveBeenCalled()
  })

  it("throws away one that has not begun yet", async () => {
    const { slot, request, phase } = compose()
    slot.start(request)
    slot.stepAside()
    expect(phase()).toBe("idle")
    expect(FakeCapture.last.cancelled).toBe(true)
  })

  it("drops the send that waited, and says so", async () => {
    const { slot, request, delivered } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    slot.stepAside()
    expect(slot.getState()).toMatchObject({
      phase: "transcribing",
      sendPending: false,
    })
    await pass()
    expect(delivered).toEqual(["hello world"])
    expect(send).not.toHaveBeenCalled()
    expect(request.notice.mock.calls).toEqual([[{ kind: "notSent" }]])
  })

  it("lets the person come back and send after all", async () => {
    const { slot, request } = await recording()
    const first = vi.fn()
    const second = vi.fn()
    slot.sendWhenDone(first)
    slot.stepAside()
    slot.sendWhenDone(second)
    await pass()
    expect(first).not.toHaveBeenCalled()
    expect(second).toHaveBeenCalledOnce()
    expect(request.notice).not.toHaveBeenCalled()
  })
})

describe("a page that is hidden", () => {
  const hide = (now: boolean) => {
    hidden = now
    document.dispatchEvent(new Event("visibilitychange"))
  }

  it("ends the recording on a phone", async () => {
    h.phone = true
    const { delivered } = await recording()
    hide(true)
    await pass()
    expect(delivered).toEqual(["hello world"])
  })

  it("drops the send that waited on a phone", async () => {
    h.phone = true
    const { slot, delivered } = await recording()
    const send = vi.fn()
    slot.sendWhenDone(send)
    hide(true)
    await pass()
    expect(delivered).toEqual(["hello world"])
    expect(send).not.toHaveBeenCalled()
  })

  it("does not on a computer", async () => {
    const { phase } = await recording()
    hide(true)
    await pass(5_000)
    expect(phase()).toBe("recording")
  })

  it("is not left while Android asks for the microphone", async () => {
    h.phone = true
    const { slot, request, phase } = compose()
    slot.start(request)
    hide(true)
    await pass(10_000)
    expect(phase()).toBe("starting")
    FakeCapture.last.open()
    await pass(500)
    hide(false)
    await pass(5_000)
    expect(phase()).toBe("recording")
  })

  it("is left when it stays hidden once recording", async () => {
    h.phone = true
    const { slot, request } = compose()
    slot.start(request)
    hide(true)
    FakeCapture.last.open()
    await pass(1_000)
    expect(FakeCapture.last.stopped).toBe(true)
  })
})
