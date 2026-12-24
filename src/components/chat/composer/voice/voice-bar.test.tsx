import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { VoicePhase } from "@/lib/voice/session"
import type { VoiceProblem } from "@/lib/voice/types"
import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

import { fakeVoice } from "./fake-voice"
import { VoiceBar } from "./voice-bar"

const env = vi.hoisted(() => ({ desktop: true, reduced: false }))
const openSettingsWindow = vi.hoisted(() => vi.fn(() => Promise.resolve()))
const voiceOpenMicSettings = vi.hoisted(() => vi.fn(() => Promise.resolve()))

vi.mock("@/lib/api", () => ({ openSettingsWindow }))
vi.mock("@/lib/voice/api", () => ({ voiceOpenMicSettings }))
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isDesktop: () => env.desktop,
}))
vi.mock("@/hooks/use-chat-motion", () => ({
  useReducedMotion: () => env.reduced,
}))

const context = {
  setTransform: vi.fn(),
  clearRect: vi.fn(),
  fillRect: vi.fn(),
  fillStyle: "",
  globalAlpha: 1,
}

function Composer({ voice }: { voice: ComposerVoice }) {
  return (
    <div className="codeg-composer-chrome">
      <textarea aria-label="Message" />
      <VoiceBar voice={voice} />
    </div>
  )
}

const tree = (voice: ComposerVoice) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    <Composer voice={voice} />
  </NextIntlClientProvider>
)

function show(changes: Partial<ComposerVoice>) {
  const voice = fakeVoice(changes)
  const view = render(tree(voice))
  return { voice, again: (next: ComposerVoice) => view.rerender(tree(next)) }
}

const button = (name: string) => screen.getByRole("button", { name })
const spoken = () => document.querySelector("body > .sr-only")

beforeEach(() => {
  env.desktop = true
  env.reduced = false
  vi.clearAllMocks()
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
    context as never
  )
})

afterEach(() => {
  cleanup()
  document.body.replaceChildren()
  vi.restoreAllMocks()
})

describe("VoiceBar", () => {
  it("draws nothing when idle", () => {
    show({})
    expect(screen.queryByRole("group")).toBeNull()
  })

  it("can be ended while the microphone still starts", () => {
    const { voice } = show({ phase: "starting" })
    expect(screen.getByText("Starting the microphone…")).toBeInTheDocument()
    fireEvent.click(button("Done"))
    expect(voice.finish).toHaveBeenCalledOnce()
    fireEvent.click(button("Discard"))
    expect(voice.discard).toHaveBeenCalledOnce()
  })

  it("shows the time and what was heard while recording", async () => {
    show({
      phase: "recording",
      startedAt: Date.now() - 75_200,
      partial: { stable: "open the ", tail: "settin" },
    })
    expect(screen.getByRole("timer")).toHaveTextContent("1:15")
    expect(screen.getByRole("timer")).toHaveAccessibleName("Recorded 1:15")
    expect(screen.getByText("settin")).toHaveClass("text-muted-foreground")
    expect(screen.getByText(/open the/)).toBeInTheDocument()
    await waitFor(() => expect(spoken()).toHaveTextContent("Recording"))
  })

  it("draws the levels without rendering", () => {
    vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(52)
    vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(20)
    let level: (level: number) => void = () => {}
    const onLevel = vi.fn((cb: (level: number) => void) => {
      level = cb
      return () => {}
    })
    show({ phase: "recording", onLevel })
    context.fillRect.mockClear()
    level(1)
    // 11 bars, 5 px apart, the newest at the end and as tall as the row.
    expect(context.fillRect).toHaveBeenCalledTimes(11)
    expect(context.fillRect).toHaveBeenLastCalledWith(50, 0, 2, 20)
    expect(onLevel).toHaveBeenCalledOnce()
  })

  it("keeps the bars still under reduced motion", () => {
    env.reduced = true
    vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(20)
    let level: (level: number) => void = () => {}
    show({
      phase: "recording",
      onLevel: (cb) => {
        level = cb
        return () => {}
      },
    })
    level(1)
    level(0)
    const heights = context.fillRect.mock.calls.map((call) => call[3])
    expect(new Set(heights)).toEqual(new Set([7]))
  })

  it("says it is recognizing, and that a send waits", () => {
    const { voice } = show({ phase: "transcribing", sendPending: true })
    expect(screen.getByText("Recognizing…")).toBeInTheDocument()
    expect(screen.getByText("Sends when the text is ready")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Done" })).toBeNull()
    fireEvent.click(button("Cancel"))
    expect(voice.discard).toHaveBeenCalledOnce()
  })

  it("lets polishing be skipped, with nothing to throw away", () => {
    const { voice } = show({ phase: "polishing" })
    expect(screen.getAllByRole("button")).toHaveLength(1)
    fireEvent.click(button("Skip"))
    expect(voice.skipPolish).toHaveBeenCalledOnce()
  })

  it("takes the focus the microphone button lost, and only that", () => {
    const { again } = show({})
    screen.getByLabelText("Message").focus()
    again(fakeVoice({ phase: "starting" }))
    expect(screen.getByLabelText("Message")).toHaveFocus()
    screen.getByLabelText("Message").blur()
    again(fakeVoice({ phase: "recording" }))
    expect(screen.getByRole("group", { name: "Voice input" })).toHaveFocus()
  })

  it("does not pass its clicks on to the composer", () => {
    const onClick = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <div onClick={onClick}>
          <VoiceBar voice={fakeVoice({ phase: "transcribing" })} />
        </div>
      </NextIntlClientProvider>
    )
    fireEvent.click(screen.getByText("Recognizing…"))
    expect(onClick).not.toHaveBeenCalled()
  })
})

describe("VoiceBar, an error", () => {
  const failed = (
    problem: VoiceProblem | null,
    more?: Partial<ComposerVoice>
  ) => show({ phase: "error", problem, ...more })

  it("gives the reason, another try and a way out", () => {
    const { voice } = failed("network", { canRetry: true })
    expect(screen.getByRole("alert")).toHaveTextContent("Could not connect.")
    fireEvent.click(button("Try again"))
    expect(voice.retry).toHaveBeenCalledOnce()
    fireEvent.click(button("Dismiss"))
    expect(voice.discard).toHaveBeenCalledOnce()
    expect(screen.queryByRole("button", { name: "Settings" })).toBeNull()
  })

  it("has words for a failure without a name", () => {
    failed(null)
    expect(screen.getByRole("alert")).toHaveTextContent("Voice input failed.")
  })

  it("opens the system's settings for a microphone it may not use", () => {
    const { voice } = failed("mic_denied")
    fireEvent.click(button("Open system settings"))
    expect(voiceOpenMicSettings).toHaveBeenCalledOnce()
    // Allowed by now: records anew, there is nothing to recognize again.
    fireEvent.click(button("Try again"))
    expect(voice.start).toHaveBeenCalledOnce()
    expect(voice.retry).not.toHaveBeenCalled()
  })

  it("has no system settings to open in a browser", () => {
    env.desktop = false
    failed("mic_denied")
    expect(
      screen.queryByRole("button", { name: "Open system settings" })
    ).toBeNull()
  })

  it.each<VoiceProblem>(["not_configured", "model_missing", "unauthorized"])(
    "leads to the voice settings for %s",
    (problem) => {
      failed(problem)
      fireEvent.click(button("Settings"))
      expect(openSettingsWindow).toHaveBeenCalledWith("voice")
    }
  )

  it("offers no other try where there is none", () => {
    failed("mic_insecure")
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull()
  })
})

describe("VoiceBar, Escape", () => {
  /** What would close or stop something else. */
  const elsewhere = vi.fn()
  beforeEach(() => document.addEventListener("keydown", elsewhere, true))
  afterEach(() => document.removeEventListener("keydown", elsewhere, true))

  const escape = (target: Element, init?: KeyboardEventInit) =>
    fireEvent.keyDown(target, { key: "Escape", ...init })
  const message = () => screen.getByLabelText("Message")

  function addLayer(html: string): Element {
    document.body.insertAdjacentHTML("beforeend", html)
    return document.body.lastElementChild!
  }

  it.each<VoicePhase>(["starting", "recording", "transcribing", "polishing"])(
    "is the bar's while %s",
    (phase) => {
      const { voice } = show({ phase })
      expect(escape(message())).toBe(false)
      expect(voice.discard).toHaveBeenCalledOnce()
      expect(elsewhere).not.toHaveBeenCalled()
    }
  )

  it("says that the recording is gone", async () => {
    show({ phase: "recording" })
    escape(document.body)
    await waitFor(() =>
      expect(spoken()).toHaveTextContent("Recording discarded")
    )
  })

  it.each<VoicePhase>(["idle", "error"])("is not the bar's: %s", (phase) => {
    const { voice } = show({ phase, canRetry: true })
    escape(message())
    expect(voice.discard).not.toHaveBeenCalled()
    expect(elsewhere).toHaveBeenCalledOnce()
  })

  it.each([
    ["a dialog", '<div role="dialog" data-state="open"></div>'],
    ["a confirmation", '<div role="alertdialog"></div>'],
    ["a menu", '<div role="menu" data-state="open"></div>'],
    ["the @ list", '<div data-placement="above"><i role="listbox"></i></div>'],
    ["the / list", '<div data-testid="slash-menu"></div>'],
    ["the / list of a task", '<div data-placement="below"></div>'],
  ])("goes to %s first", (_what, html) => {
    const { voice } = show({ phase: "recording" })
    const layer = addLayer(html)
    escape(message())
    expect(voice.discard).not.toHaveBeenCalled()
    layer.remove()
    escape(message())
    expect(voice.discard).toHaveBeenCalledOnce()
  })

  it.each([
    ["fading out", '<div role="dialog" data-state="closed"></div>'],
    ["hidden", '<div role="listbox" style="visibility: hidden"></div>'],
    [
      "under the dialog the composer is in",
      '<div aria-hidden="true"><div role="dialog"></div></div>',
    ],
  ])("does not wait for a layer %s", (_what, html) => {
    const { voice } = show({ phase: "recording" })
    addLayer(html)
    escape(message())
    expect(voice.discard).toHaveBeenCalledOnce()
  })

  it("comes before the dialog the composer is in", () => {
    const voice = fakeVoice({ phase: "recording" })
    render(<div role="dialog">{tree(voice)}</div>)
    escape(message())
    expect(voice.discard).toHaveBeenCalledOnce()
    expect(elsewhere).not.toHaveBeenCalled()
  })

  it("is the input method's while composing", () => {
    const { voice } = show({ phase: "recording" })
    escape(message(), { isComposing: true })
    escape(message(), { keyCode: 229 } as KeyboardEventInit)
    expect(voice.discard).not.toHaveBeenCalled()
  })

  it("is another field's while typing there", () => {
    const { voice } = show({ phase: "recording" })
    const other = addLayer("<input />")
    escape(other)
    expect(voice.discard).not.toHaveBeenCalled()
    escape(addLayer("<button></button>"))
    expect(voice.discard).toHaveBeenCalledOnce()
  })

  it("leaves a composer that is not on screen alone", () => {
    const voice = fakeVoice({ phase: "transcribing" })
    render(<div style={{ visibility: "hidden" }}>{tree(voice)}</div>)
    escape(document.body)
    expect(voice.discard).not.toHaveBeenCalled()
  })

  it("held down, it goes no further than the bar", () => {
    const { again } = show({ phase: "recording" })
    escape(message())
    act(() => again(fakeVoice()))
    escape(message(), { repeat: true })
    expect(elsewhere).not.toHaveBeenCalled()
    fireEvent.keyUp(message(), { key: "Escape" })
    escape(message())
    expect(elsewhere).toHaveBeenCalledOnce()
  })
})
