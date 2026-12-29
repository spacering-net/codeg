import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  MAX_RECORDING_SECONDS,
  SAMPLE_RATE,
  type MicPermission,
} from "../types"
import { writeVoiceDevicePrefs } from "../device-prefs"
import {
  createVoiceCapture,
  listMicrophones,
  micProblemNow,
  type CaptureStartOptions,
  type VoiceCapture,
} from "./index"
import {
  FakeTrack,
  fakeBrowser,
  fakeStream,
  settled,
  type FakeBrowser,
} from "./test-fakes"

const mocks = vi.hoisted(() => ({
  permission: vi.fn<(request: boolean) => Promise<MicPermission>>(),
  keepAwake: vi.fn<(on: boolean) => Promise<void>>(),
  appInfo: vi.fn<() => Promise<{ features: string[] } | null>>(),
  inApp: false,
}))

vi.mock("../api", () => ({ voiceMicPermission: mocks.permission }))
vi.mock("@/lib/native-shell", () => ({
  setKeepAwake: mocks.keepAwake,
  loadNativeShellInfo: mocks.appInfo,
}))
vi.mock("@/lib/transport/detect", () => ({ isNativeShell: () => mocks.inApp }))

const BUILT_IN = { deviceId: "built-in", label: "Built-in Microphone" }
const HEADSET = { deviceId: "headset", label: "Headset" }

let browser: FakeBrowser
/** The test's own, ended after it. */
const captures: VoiceCapture[] = []

function newCapture(): VoiceCapture {
  const capture = createVoiceCapture()
  captures.push(capture)
  return capture
}

beforeEach(() => {
  vi.useFakeTimers()
  window.localStorage.clear()
  mocks.permission.mockReset().mockResolvedValue("unsupported")
  mocks.keepAwake.mockReset().mockResolvedValue()
  mocks.appInfo.mockReset().mockResolvedValue(null)
  mocks.inApp = false
  browser = fakeBrowser([BUILT_IN, HEADSET])
})

afterEach(async () => {
  for (const capture of captures.splice(0)) capture.cancel()
  await settled()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

async function begin(capture: VoiceCapture, options?: CaptureStartOptions) {
  const starting = capture.start(options)
  await settled()
  browser.say(100)
  return starting
}

async function end(capture: VoiceCapture) {
  const stopping = capture.stop()
  await vi.advanceTimersByTimeAsync(1000)
  return stopping
}

function openTracks(): FakeTrack[] {
  return browser.tracks.filter((track) => track.readyState === "live")
}

/** The samples of so many milliseconds, give or take what the resampler of a
 *  microphone that went away still held. */
function expectLength(pcm: Int16Array, ms: number) {
  expect(Math.abs(pcm.length - (ms * SAMPLE_RATE) / 1000)).toBeLessThan(40)
}

describe("recording", () => {
  it("hands out pieces that join up to the whole recording", async () => {
    const capture = newCapture()
    const pieces: Array<{ pcm: Int16Array; offset: number }> = []
    const levels: number[] = []
    capture.onChunk((pcm, offset) => pieces.push({ pcm, offset }))
    capture.onLevel((level) => levels.push(level))
    await expect(begin(capture)).resolves.toEqual({
      label: BUILT_IN.label,
      fellBack: false,
    })
    browser.say(900)
    expect(pieces).toHaveLength(10)
    expect(levels.every((level) => level > 0.5 && level <= 1)).toBe(true)

    const { pcm, interrupted, silent } = await end(capture)
    let next = 0
    for (const piece of pieces) {
      expect(piece.offset).toBe(next)
      expect(pcm.slice(next, next + piece.pcm.length)).toEqual(piece.pcm)
      next += piece.pcm.length
    }
    expect(next).toBe(pcm.length)
    expectLength(pcm, 1000)
    expect({ interrupted, silent }).toEqual({
      interrupted: false,
      silent: false,
    })
  })

  it("asks for one clear channel", async () => {
    await begin(newCapture())
    expect(browser.getUserMedia).toHaveBeenCalledExactlyOnceWith({
      audio: {
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    })
  })

  it("takes the end of the word after the stop, to the last sample", async () => {
    const capture = newCapture()
    await begin(capture)
    const stopping = capture.stop()
    browser.say(130)
    await vi.advanceTimersByTimeAsync(249)
    browser.say(30)
    await vi.advanceTimersByTimeAsync(1)
    const { pcm } = await stopping
    expectLength(pcm, 260)
    expect(openTracks()).toEqual([])
    expect(browser.contexts[0].state).toBe("closed")
    // A second stop is the same one.
    expect((await capture.stop()).pcm).toBe(pcm)
    capture.cancel()
    expect(capture.pcm()).toEqual(pcm)
  })

  it("records nothing more once it is over", async () => {
    const capture = newCapture()
    const onChunk = vi.fn()
    capture.onChunk(onChunk)
    await begin(capture)
    capture.cancel()
    capture.cancel()
    browser.say(300)
    expect(onChunk).toHaveBeenCalledTimes(1)
    expect(capture.pcm()).toHaveLength(0)
    expect(openTracks()).toEqual([])
    await expect(capture.stop()).resolves.toMatchObject({ silent: true })
  })

  it("keeps the screen on for just as long", async () => {
    const release = vi.fn(async () => {})
    const request = vi.fn(async () => ({ released: false, release }))
    Object.defineProperty(navigator, "wakeLock", {
      configurable: true,
      value: { request },
    })
    try {
      const capture = newCapture()
      await begin(capture)
      await settled()
      expect(mocks.keepAwake.mock.calls).toEqual([[true]])
      expect(request).toHaveBeenCalledExactlyOnceWith("screen")
      await end(capture)
      expect(mocks.keepAwake.mock.calls).toEqual([[true], [false]])
      expect(release).toHaveBeenCalledOnce()
    } finally {
      Reflect.deleteProperty(navigator, "wakeLock")
    }
  })

  it("reads the recorder itself where the browser cannot load it", async () => {
    browser.addModule.mockImplementation(async (url) => {
      if (!url.startsWith("blob:")) throw new DOMException("no", "AbortError")
    })
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ ok: true, text: async () => "" }))
    )
    URL.createObjectURL ??= () => ""
    URL.revokeObjectURL ??= () => {}
    const make = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:it")
    const revoke = vi.spyOn(URL, "revokeObjectURL").mockReturnValue()
    await begin(newCapture())
    expect(browser.addModule).toHaveBeenLastCalledWith("blob:it")
    expect(revoke).toHaveBeenCalledWith("blob:it")

    browser.addModule.mockRejectedValue(new DOMException("no", "AbortError"))
    await expect(newCapture().start()).rejects.toMatchObject({
      problem: "mic_unsupported",
    })
    expect(openTracks()).toHaveLength(1)
    make.mockRestore()
    revoke.mockRestore()
  })
})

describe("limits", () => {
  it("ends after so long without a voice, counted from the last one", async () => {
    const capture = newCapture()
    const onLimit = vi.fn()
    capture.onLimit(onLimit)
    await begin(capture, { silenceLimitMs: 2000 })
    browser.say(1500, 0.001)
    browser.say(200)
    browser.say(1800, 0.001)
    expect(onLimit).not.toHaveBeenCalled()
    browser.say(1000, 0.001)
    expect(onLimit).toHaveBeenCalledExactlyOnceWith("silence")
  })

  it("has no limit on silence unless asked", async () => {
    const capture = newCapture()
    const onLimit = vi.fn()
    capture.onLimit(onLimit)
    await begin(capture)
    browser.say(120_000, 0, 100)
    expect(onLimit).not.toHaveBeenCalled()
  })

  it("ends at the longest recording and never goes past it", async () => {
    browser.rate = SAMPLE_RATE
    const capture = newCapture()
    const onLimit = vi.fn()
    capture.onLimit(onLimit)
    await begin(capture)
    browser.say(MAX_RECORDING_SECONDS * 1000 - 1000, 0.2, 100)
    expect(onLimit).not.toHaveBeenCalled()
    browser.say(2000, 0.2, 100)
    expect(onLimit).toHaveBeenCalledExactlyOnceWith("max_length")
    const { pcm } = await end(capture)
    expect(pcm).toHaveLength(MAX_RECORDING_SECONDS * SAMPLE_RATE)
  })

  it("says when there was nothing to hear", async () => {
    const capture = newCapture()
    const starting = capture.start()
    await settled()
    browser.say(3000, 0.001)
    await starting
    await expect(end(capture)).resolves.toMatchObject({ silent: true })
  })
})

describe("ending it before it began", () => {
  it.each(["cancel", "stop"] as const)(
    "closes a microphone that opens after %s",
    async (how) => {
      let allow!: (stream: MediaStream) => void
      browser.getUserMedia.mockReturnValue(
        new Promise((resolve) => {
          allow = resolve
        })
      )
      const capture = newCapture()
      const starting = capture.start()
      const refused = expect(starting).rejects.toMatchObject({
        name: "MicError",
      })
      await settled()
      const ended = capture[how]()
      // Without waiting for the person to answer the prompt.
      await refused
      if (ended) expect((await ended).pcm).toHaveLength(0)
      const track = new FakeTrack("late", "Late")
      allow(fakeStream(track))
      await settled()
      expect(track.readyState).toBe("ended")
      expect(browser.contexts).toHaveLength(0)
      expect(mocks.keepAwake).not.toHaveBeenCalled()
    }
  )

  it("closes one that has not given any audio yet", async () => {
    const capture = newCapture()
    const refused = expect(capture.start()).rejects.toMatchObject({
      name: "MicError",
    })
    await settled()
    expect(openTracks()).toHaveLength(1)
    capture.cancel()
    await refused
    expect(openTracks()).toEqual([])
    expect(browser.contexts[0].state).toBe("closed")
  })

  it("never opens one when it was ended first", async () => {
    const capture = newCapture()
    capture.cancel()
    await expect(capture.start()).rejects.toMatchObject({ name: "MicError" })
    expect(browser.getUserMedia).not.toHaveBeenCalled()
  })
})

describe("what is wrong with the microphone", () => {
  it.each([
    ["NotAllowedError", "mic_denied"],
    ["SecurityError", "mic_denied"],
    ["NotFoundError", "mic_missing"],
    ["NotReadableError", "mic_busy"],
    ["AbortError", "mic_busy"],
    ["NotSupportedError", "mic_unsupported"],
  ])("tells %s as %s", async (name, problem) => {
    browser.getUserMedia.mockRejectedValue(new DOMException("no", name))
    await expect(newCapture().start()).rejects.toMatchObject({
      name: "MicError",
      problem,
    })
  })

  it("gives up on one that never gives audio", async () => {
    const refused = expect(newCapture().start()).rejects.toMatchObject({
      problem: "mic_busy",
    })
    await vi.advanceTimersByTimeAsync(6000)
    await refused
    expect(openTracks()).toEqual([])
  })

  it("does not record without the system's permission", async () => {
    mocks.permission.mockResolvedValue("denied")
    await expect(newCapture().start()).rejects.toMatchObject({
      problem: "mic_denied",
    })
    expect(mocks.permission).toHaveBeenCalledWith(true)
    expect(browser.getUserMedia).not.toHaveBeenCalled()
  })

  it("knows a page that gets no microphone", () => {
    expect(micProblemNow()).toBeNull()
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: undefined,
    })
    vi.stubGlobal("isSecureContext", false)
    expect(micProblemNow()).toBe("mic_insecure")
    vi.stubGlobal("isSecureContext", true)
    expect(micProblemNow()).toBe("mic_unsupported")
  })
})

describe("in the mobile app", () => {
  // The answer is kept for the page's life.
  async function freshCapture() {
    vi.resetModules()
    mocks.inApp = true
    return import("./index")
  }

  it("waits for the app to say that it is too old", async () => {
    mocks.appInfo.mockResolvedValue({ features: ["haptics"] })
    const page = await freshCapture()
    expect(page.micProblemNow()).toBeNull()
    await expect(page.createVoiceCapture().start()).rejects.toMatchObject({
      problem: "mic_app_outdated",
    })
    expect(page.micProblemNow()).toBe("mic_app_outdated")
    expect(browser.getUserMedia).not.toHaveBeenCalled()
  })

  it("records in one that passes the microphone on", async () => {
    mocks.appInfo.mockResolvedValue({ features: ["microphone"] })
    const page = await freshCapture()
    await expect(begin(page.createVoiceCapture())).resolves.toMatchObject({
      label: BUILT_IN.label,
    })
  })

  it("takes a missing interface for an app built without it", async () => {
    const page = await freshCapture()
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: undefined,
    })
    expect(page.micProblemNow()).toBe("mic_app_outdated")
  })
})

describe("the chosen microphone", () => {
  const chosen = () => browser.tracks.map((track) => track.deviceId)

  it("is found by its id", async () => {
    writeVoiceDevicePrefs({ mic: HEADSET })
    await expect(begin(newCapture())).resolves.toEqual({
      label: HEADSET.label,
      fellBack: false,
    })
    expect(chosen()).toEqual(["headset"])
  })

  it("is found by its name under a new id", async () => {
    writeVoiceDevicePrefs({ mic: { ...HEADSET, deviceId: "old" } })
    await expect(begin(newCapture())).resolves.toMatchObject({
      fellBack: false,
    })
    expect(chosen()).toEqual(["headset"])
  })

  it("is found by its name once there is permission to see names", async () => {
    browser.named = false
    writeVoiceDevicePrefs({ mic: { ...HEADSET, deviceId: "old" } })
    await expect(begin(newCapture())).resolves.toEqual({
      label: HEADSET.label,
      fellBack: false,
    })
    expect(chosen()).toEqual(["built-in", "headset"])
    expect(openTracks().map((track) => track.deviceId)).toEqual(["headset"])
  })

  it("gives way to the default when it is not there", async () => {
    writeVoiceDevicePrefs({ mic: { deviceId: "gone", label: "Gone" } })
    await expect(begin(newCapture())).resolves.toEqual({
      label: BUILT_IN.label,
      fellBack: true,
    })
    expect(chosen()).toEqual(["built-in"])
  })

  it("is not guessed among two of the same name", async () => {
    browser.devices = [
      BUILT_IN,
      { deviceId: "a", label: "Same" },
      { deviceId: "b", label: "Same" },
    ]
    writeVoiceDevicePrefs({ mic: { deviceId: "old", label: "Same" } })
    await expect(begin(newCapture())).resolves.toMatchObject({
      fellBack: true,
    })
  })
})

describe("listMicrophones", () => {
  it("asks for permission only when told to", async () => {
    browser.named = false
    browser.devices = [
      { deviceId: "default", label: "Default - Built-in Microphone" },
      BUILT_IN,
      HEADSET,
    ]
    await expect(listMicrophones()).resolves.toEqual([])
    expect(browser.getUserMedia).not.toHaveBeenCalled()
    await expect(listMicrophones({ request: true })).resolves.toEqual([
      BUILT_IN,
      HEADSET,
    ])
    expect(openTracks()).toEqual([])
    await listMicrophones({ request: true })
    expect(browser.getUserMedia).toHaveBeenCalledOnce()
  })

  it("says why there are none", async () => {
    browser.named = false
    browser.getUserMedia.mockRejectedValue(
      new DOMException("no", "NotAllowedError")
    )
    await expect(listMicrophones({ request: true })).rejects.toMatchObject({
      problem: "mic_denied",
    })
  })
})

describe("interruptions", () => {
  async function recording() {
    const capture = newCapture()
    const onInterrupted = vi.fn()
    let next = 0
    capture.onInterrupted(onInterrupted)
    capture.onChunk((pcm, offset) => {
      expect(offset).toBe(next)
      next += pcm.length
    })
    await begin(capture)
    return { capture, onInterrupted }
  }

  it("goes on with the same microphone when it comes back", async () => {
    writeVoiceDevicePrefs({ mic: HEADSET })
    const { capture, onInterrupted } = await recording()
    browser.tracks[0].unplug()
    await vi.advanceTimersByTimeAsync(0)
    browser.say(500)
    await settled()
    browser.say(500)
    expect(browser.tracks.map((track) => track.deviceId)).toEqual([
      "headset",
      "headset",
    ])
    expect(browser.contexts[0].state).toBe("closed")
    const { pcm, interrupted } = await end(capture)
    // Nothing is lost of what the new one heard.
    expectLength(pcm, 1100)
    expect(interrupted).toBe(true)
    expect(onInterrupted).not.toHaveBeenCalled()
  })

  it("takes the default when the chosen one is gone", async () => {
    writeVoiceDevicePrefs({ mic: HEADSET })
    const { capture, onInterrupted } = await recording()
    browser.devices = [BUILT_IN]
    // Some browsers only tell that the devices changed.
    browser.tracks[0].readyState = "ended"
    navigator.mediaDevices.dispatchEvent(new Event("devicechange"))
    await vi.advanceTimersByTimeAsync(0)
    browser.say(100)
    await vi.advanceTimersByTimeAsync(3000)
    expect(onInterrupted).not.toHaveBeenCalled()
    expect(openTracks().map((track) => track.deviceId)).toEqual(["built-in"])
    await end(capture)
  })

  it("does not wait for a chosen one that hangs, and closes it", async () => {
    writeVoiceDevicePrefs({ mic: HEADSET })
    const { capture } = await recording()
    let answer!: (stream: MediaStream) => void
    browser.getUserMedia.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve
        })
    )
    browser.tracks[0].unplug()
    await vi.advanceTimersByTimeAsync(750)
    browser.say(100)
    await settled()
    const late = new FakeTrack("headset", HEADSET.label)
    answer(fakeStream(late))
    await settled()
    expect(late.readyState).toBe("ended")
    expect(openTracks().map((track) => track.deviceId)).toEqual(["built-in"])
    await end(capture)
  })

  it("gives up after two seconds and keeps what there is", async () => {
    const { capture, onInterrupted } = await recording()
    browser.devices = []
    browser.tracks[0].unplug()
    await vi.advanceTimersByTimeAsync(1999)
    expect(onInterrupted).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(onInterrupted).toHaveBeenCalledExactlyOnceWith("device_lost")
    expect(openTracks()).toEqual([])
    const { pcm, interrupted } = await capture.stop()
    expectLength(pcm, 100)
    expect(interrupted).toBe(true)
  })

  it("lets a track be mute for a moment", async () => {
    const { capture } = await recording()
    browser.tracks[0].setMuted(true)
    await vi.advanceTimersByTimeAsync(900)
    browser.tracks[0].setMuted(false)
    await vi.advanceTimersByTimeAsync(3000)
    expect(browser.getUserMedia).toHaveBeenCalledOnce()
    await expect(end(capture)).resolves.toMatchObject({ interrupted: false })
  })

  it("treats a longer mute as an interruption, and its end as a return", async () => {
    const { capture, onInterrupted } = await recording()
    browser.getUserMedia.mockRejectedValue(
      new DOMException("a call", "NotReadableError")
    )
    browser.tracks[0].setMuted(true)
    await vi.advanceTimersByTimeAsync(1500)
    browser.tracks[0].setMuted(false)
    await vi.advanceTimersByTimeAsync(3000)
    browser.say(200)
    expect(onInterrupted).not.toHaveBeenCalled()
    const { pcm, interrupted } = await end(capture)
    expectLength(pcm, 300)
    expect(interrupted).toBe(true)
  })

  it("says that a track stayed mute", async () => {
    const { onInterrupted } = await recording()
    browser.getUserMedia.mockRejectedValue(
      new DOMException("a call", "NotReadableError")
    )
    browser.tracks[0].setMuted(true)
    await vi.advanceTimersByTimeAsync(3000)
    expect(onInterrupted).toHaveBeenCalledExactlyOnceWith("muted")
  })

  it("resumes a suspended recording on the same microphone", async () => {
    const { capture } = await recording()
    browser.contexts[0].suspend()
    await settled()
    browser.say(200)
    await vi.advanceTimersByTimeAsync(3000)
    expect(browser.getUserMedia).toHaveBeenCalledOnce()
    const { pcm, interrupted } = await end(capture)
    expectLength(pcm, 300)
    expect(interrupted).toBe(true)
  })

  it("says that a suspended recording did not resume", async () => {
    const { onInterrupted } = await recording()
    browser.canResume = false
    browser.contexts[0].suspend()
    await vi.advanceTimersByTimeAsync(2000)
    expect(onInterrupted).toHaveBeenCalledExactlyOnceWith("suspended")
    expect(openTracks()).toEqual([])
    expect(browser.contexts.every(({ state }) => state === "closed")).toBe(true)
  })

  it("can be stopped while the microphone is away", async () => {
    const { capture, onInterrupted } = await recording()
    let answer!: (stream: MediaStream) => void
    browser.getUserMedia.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    browser.tracks[0].unplug()
    await vi.advanceTimersByTimeAsync(100)
    const { pcm, interrupted } = await capture.stop()
    expectLength(pcm, 100)
    expect(interrupted).toBe(true)
    const late = new FakeTrack("late", "Late")
    answer(fakeStream(late))
    await vi.advanceTimersByTimeAsync(3000)
    expect(late.readyState).toBe("ended")
    expect(onInterrupted).not.toHaveBeenCalled()
  })
})
