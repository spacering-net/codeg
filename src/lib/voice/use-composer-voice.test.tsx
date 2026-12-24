import { act, renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode, RefObject } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { DictationAnchor } from "@/components/chat/composer/dictation"
import type { RichComposerHandle } from "@/components/chat/composer/rich-composer"
import en from "@/i18n/messages/en.json"

import type { FakeBackend as Backend } from "./test-fakes"

const h = vi.hoisted(() => ({
  backend: null as unknown as Backend,
  micProblem: null as string | null,
  copy: vi.fn(),
  openSettings: vi.fn(),
  announce: vi.fn(),
  toast: Object.assign(vi.fn(), {
    warning: vi.fn(),
    error: vi.fn(),
    success: vi.fn(),
    dismiss: vi.fn(),
  }),
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/components/chat/composer/voice/announce", () => ({
  announce: h.announce,
}))
vi.mock("@/lib/api", () => ({ openSettingsWindow: h.openSettings }))
vi.mock("@/lib/utils", async (original) => ({
  ...(await original<typeof import("@/lib/utils")>()),
  copyTextToClipboard: h.copy,
}))
vi.mock("@/lib/transport", () => ({
  getShellTransport: () => ({}),
  isDesktop: () => false,
}))
vi.mock("@/lib/mobile-ui", () => ({
  isMobileShell: () => false,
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
vi.mock("./text", () => ({ cleanTranscript: async (text: string) => text }))

import { resetVoiceControllerForTests } from "./controller"
import { resetVoiceStoreForTests } from "./store"
import {
  deferred,
  FakeBackend,
  FakeCapture,
  fakeSettings,
  fakeStatus,
  voiceError,
} from "./test-fakes"
import type { VoiceTranscript } from "./types"
import {
  useComposerVoice,
  type ComposerVoiceOptions,
} from "./use-composer-voice"

const words = en.Voice

/** An editor as far as a dictation sees it. */
function fakeEditor() {
  const inserted: string[] = []
  const anchors: { released: boolean }[] = []
  const handle = {
    getEditor: () => null,
    beginDictation: (): DictationAnchor => {
      const anchor = { released: false }
      anchors.push(anchor)
      return {
        insert: async (text) => {
          if (anchor.released) return false
          inserted.push(text)
          return true
        },
        context: () => ({ before: "", after: "" }),
        release: () => {
          anchor.released = true
        },
      }
    },
  } as unknown as RichComposerHandle
  const ref: RefObject<RichComposerHandle | null> = { current: handle }
  return { ref, inserted, anchors }
}

const wrapper = ({ children }: { children: ReactNode }) => (
  <NextIntlClientProvider locale="en" timeZone="UTC" messages={en}>
    {children}
  </NextIntlClientProvider>
)

const pass = (ms = 0) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })

/** A composer with the settings read. */
async function mount(options: Partial<ComposerVoiceOptions> = {}) {
  const editor = fakeEditor()
  const view = renderHook(
    (props: ComposerVoiceOptions) => useComposerVoice(props),
    {
      wrapper,
      initialProps: { editorRef: editor.ref, ownerKey: "a", ...options },
    }
  )
  await pass()
  const show = (changes: Partial<ComposerVoiceOptions>) =>
    view.rerender({
      editorRef: editor.ref,
      ownerKey: "a",
      ...options,
      ...changes,
    })
  return { ...view, ...editor, show, voice: () => view.result.current }
}

async function speak(voice: () => ReturnType<typeof useComposerVoice>) {
  act(() => voice().start())
  FakeCapture.last.open()
  await pass()
  act(() => FakeCapture.last.hear(2))
  await pass()
}

beforeEach(() => {
  vi.useFakeTimers()
  h.backend = new FakeBackend()
  h.micProblem = null
  h.copy.mockReset().mockResolvedValue(true)
  h.openSettings.mockReset().mockResolvedValue(undefined)
  h.announce.mockReset()
  h.toast.mockReset().mockReturnValue("toast-1")
  h.toast.warning.mockReset()
  h.toast.error.mockReset()
  h.toast.success.mockReset()
  h.toast.dismiss.mockReset()
  FakeCapture.all = []
  window.localStorage.clear()
  resetVoiceControllerForTests()
  resetVoiceStoreForTests()
})

afterEach(() => {
  vi.useRealTimers()
})

describe("useComposerVoice", () => {
  it("records, and puts the text in the editor", async () => {
    const { voice, inserted, anchors } = await mount()
    await speak(voice)
    expect(voice()).toMatchObject({
      phase: "recording",
      startedAt: expect.any(Number),
      partial: { stable: "32000", tail: "" },
    })
    act(() => voice().toggle())
    expect(voice().phase).toBe("transcribing")
    await pass()
    expect(voice().phase).toBe("idle")
    expect(inserted).toEqual(["hello world"])
    expect(anchors).toEqual([{ released: true }])
    expect(h.toast).not.toHaveBeenCalled()
    expect(h.announce.mock.calls).toEqual([[words.announce.inserted]])
  })

  it("passes on how loud it is", async () => {
    const { voice } = await mount()
    const levels: number[] = []
    const stop = voice().onLevel((level) => levels.push(level))
    await speak(voice)
    expect(levels).toEqual([0.5])
    stop()
    act(() => FakeCapture.last.hear(1))
    await pass()
    expect(levels).toEqual([0.5])
  })

  it("cannot be started while the composer takes no input", async () => {
    const { voice } = await mount({ disabled: true })
    act(() => voice().start())
    expect(voice()).toMatchObject({ phase: "idle", disabled: true })
    expect(FakeCapture.all).toEqual([])
  })
})

describe("before it can record", () => {
  it.each([
    ["no engine was chosen", { engine: null }, { ready: false }],
    ["the model is missing", {}, { ready: false }],
  ])("opens the first-use panel when %s", async (_, settings, status) => {
    h.backend.settings = fakeSettings(settings)
    h.backend.status = fakeStatus(status)
    const { voice, anchors } = await mount()
    act(() => voice().start())
    expect(voice()).toMatchObject({ phase: "idle", setupOpen: true })
    expect(FakeCapture.all).toEqual([])
    expect(anchors).toEqual([])
  })

  it("does not wait for a model that is still loading", async () => {
    h.backend.prepare = () => new Promise(() => {})
    const { voice } = await mount()
    await speak(voice)
    expect(voice()).toMatchObject({ phase: "recording", setupOpen: false })
  })

  it("tells first that this page has no microphone", async () => {
    h.micProblem = "mic_insecure"
    h.backend.settings = fakeSettings({ engine: null })
    h.backend.status = fakeStatus({ ready: false })
    const { voice, anchors } = await mount()
    act(() => voice().start())
    expect(voice()).toMatchObject({
      phase: "error",
      problem: "mic_insecure",
      setupOpen: false,
    })
    act(() => voice().discard())
    expect(voice().phase).toBe("idle")
    expect(anchors).toEqual([{ released: true }])
  })

  it("loads the engine ahead, once in a while", async () => {
    const prepare = vi.fn(async () => {})
    h.backend.prepare = prepare
    const { voice } = await mount()
    await pass(60_000)
    voice().prewarm()
    voice().prewarm()
    expect(prepare).toHaveBeenCalledOnce()
    await pass(60_000)
    voice().prewarm()
    expect(prepare).toHaveBeenCalledTimes(2)
  })
})

describe("whether it shows", () => {
  it("shows until the settings say it is off, and remembers that", async () => {
    h.backend.settings = fakeSettings({ enabled: false })
    const answer = deferred()
    const { voiceGetSettings } = h.backend.api
    h.backend.api.voiceGetSettings = async () => {
      await answer.promise
      return voiceGetSettings()
    }
    const first = await mount()
    expect(first.voice().visible).toBe(true)
    answer.resolve()
    await pass()
    expect(first.voice().visible).toBe(false)
    act(() => first.voice().start())
    expect(first.voice().phase).toBe("idle")
    first.unmount()

    // The next page load.
    resetVoiceStoreForTests()
    h.backend.api.voiceGetSettings = () => new Promise(() => {})
    const second = await mount()
    expect(second.voice().visible).toBe(false)
  })
})

describe("the composer's send", () => {
  it("is let through when nothing is under way", async () => {
    const { voice } = await mount()
    expect(voice().interceptSend(vi.fn())).toBe(false)
  })

  it("waits for the text", async () => {
    const { voice, inserted } = await mount()
    await speak(voice)
    const send = vi.fn(() => expect(inserted).toEqual(["hello world"]))
    act(() => {
      expect(voice().interceptSend(send)).toBe(true)
    })
    expect(voice().sendPending).toBe(true)
    await pass()
    expect(send).toHaveBeenCalledOnce()
    expect(voice().sendPending).toBe(false)
  })

  it("does not follow the person to another conversation", async () => {
    const saveToDraft = vi.fn(() => true)
    const { voice, show } = await mount({ saveToDraft })
    await speak(voice)
    const send = vi.fn()
    act(() => {
      voice().interceptSend(send)
    })
    show({ ownerKey: "b" })
    await pass()
    expect(send).not.toHaveBeenCalled()
    expect(saveToDraft).toHaveBeenCalledWith("hello world")
  })
})

describe("a composer in the background", () => {
  it("gets the text of the recording it ended, unsent", async () => {
    const saveToDraft = vi.fn(() => true)
    const { voice, show, inserted } = await mount({ saveToDraft })
    await speak(voice)
    const send = vi.fn()
    act(() => {
      voice().interceptSend(send)
    })
    show({ active: false })
    expect(voice()).toMatchObject({ phase: "transcribing", sendPending: false })
    await pass()
    expect(inserted).toEqual(["hello world"])
    expect(saveToDraft).not.toHaveBeenCalled()
    expect(send).not.toHaveBeenCalled()
    expect(h.toast.warning).toHaveBeenCalledWith(words.toasts.notSent)
  })

  it("cannot be started until it is looked at again", async () => {
    const { voice, show } = await mount({ active: false })
    act(() => voice().start())
    expect(voice().phase).toBe("idle")
    expect(FakeCapture.all).toEqual([])
    show({ active: true })
    act(() => voice().start())
    expect(voice().phase).toBe("starting")
    show({ active: false })
    expect(voice().phase).toBe("idle")
    expect(FakeCapture.last.cancelled).toBe(true)
  })
})

describe("leaving the composer", () => {
  it("saves the text to the draft it was meant for", async () => {
    const saveToDraft = vi.fn(() => true)
    const other = vi.fn(() => true)
    const { voice, show, inserted } = await mount({ saveToDraft })
    await speak(voice)
    show({ ownerKey: "b", saveToDraft: other })
    expect(voice().phase).toBe("idle")
    await pass()
    expect(saveToDraft).toHaveBeenCalledWith("hello world")
    expect(other).not.toHaveBeenCalled()
    expect(inserted).toEqual([])
    expect(h.toast).toHaveBeenCalledWith(words.toasts.savedToDraft)
    expect(h.announce.mock.calls).toEqual([[words.announce.inserted]])
  })

  it("puts it in the composer when the person is back already", async () => {
    const answer = deferred<VoiceTranscript>()
    h.backend.recognize = () => answer.promise
    const saveToDraft = vi.fn(() => true)
    const first = await mount({ saveToDraft })
    await speak(first.voice)
    first.unmount()
    const again = await mount()
    answer.resolve({ text: "hello world", language: null })
    await pass()
    expect(again.inserted).toEqual(["hello world"])
    expect(saveToDraft).not.toHaveBeenCalled()
  })

  it("keeps it out of a composer that dictates again", async () => {
    const answers = [deferred<VoiceTranscript>(), deferred<VoiceTranscript>()]
    let asked = 0
    h.backend.recognize = () => answers[asked++].promise
    const saveToDraft = vi.fn(() => true)
    const first = await mount({ saveToDraft })
    await speak(first.voice)
    first.unmount()
    const again = await mount({ saveToDraft })
    await speak(again.voice)
    answers[0].resolve({ text: "before", language: null })
    await pass()
    expect(again.inserted).toEqual([])
    expect(h.toast).toHaveBeenCalledWith(
      words.toasts.composerGone,
      expect.objectContaining({ description: "before" })
    )
  })

  it.each([
    ["there is no draft", undefined],
    ["the draft is gone", () => false],
  ])("offers it to copy when %s", async (_, saveToDraft) => {
    const { voice, unmount } = await mount({ saveToDraft })
    await speak(voice)
    unmount()
    await pass()
    expect(h.toast).toHaveBeenCalledWith(
      words.toasts.composerGone,
      expect.objectContaining({ description: "hello world" })
    )
    expect(h.announce).not.toHaveBeenCalled()

    // It stays until the text is copied.
    const { action } = h.toast.mock.calls[0][1]
    const event = { preventDefault: vi.fn() }
    h.copy.mockResolvedValueOnce(false)
    action.onClick(event)
    await pass()
    expect(event.preventDefault).toHaveBeenCalled()
    expect(h.toast.dismiss).not.toHaveBeenCalled()
    action.onClick(event)
    await pass()
    expect(h.copy).toHaveBeenLastCalledWith("hello world")
    expect(h.toast.dismiss).toHaveBeenCalledWith("toast-1")
    expect(h.toast.success).toHaveBeenCalledWith(words.toasts.copied)
  })

  it("offers to try again when the recognition fails afterwards", async () => {
    h.backend.recognize = () => Promise.reject(voiceError("engine_failed"))
    const saveToDraft = vi.fn(() => true)
    const { voice, unmount } = await mount({ saveToDraft })
    await speak(voice)
    unmount()
    await pass()
    expect(h.toast.error).toHaveBeenCalledWith(
      words.errors.engine_failed,
      expect.objectContaining({ duration: Infinity })
    )
    h.backend.recognize = () => Promise.resolve({ text: "ok", language: null })
    h.toast.error.mock.calls[0][1].action.onClick()
    await pass()
    expect(saveToDraft).toHaveBeenCalledWith("ok")
  })
})

describe("what is told in passing", () => {
  it("is the microphone that is not there, once", async () => {
    window.localStorage.setItem(
      "settings:voice-device:v1",
      JSON.stringify({ mic: { deviceId: "x", label: "Headset" } })
    )
    const { voice } = await mount()
    for (let i = 0; i < 2; i++) {
      act(() => voice().start())
      FakeCapture.last.open({ label: "Built-in", fellBack: true })
      await pass()
      act(() => voice().discard())
      await pass()
    }
    expect(h.toast.mock.calls).toEqual([
      ["“Headset” is not connected. Using “Built-in”."],
    ])
  })

  it("is that nothing was heard, with the way to the settings", async () => {
    const { voice } = await mount()
    await speak(voice)
    FakeCapture.last.result = { silent: true }
    act(() => voice().finish())
    await pass()
    const [text, { action }] = h.toast.mock.calls[0]
    expect(text).toBe(words.toasts.silent)
    action.onClick()
    expect(h.openSettings).toHaveBeenCalledWith("voice")
  })
})
