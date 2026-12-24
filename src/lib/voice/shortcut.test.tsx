import { useRef, type ReactNode } from "react"
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { fakeVoice } from "@/components/chat/composer/voice/fake-voice"
import {
  SHORTCUTS_STORAGE_KEY,
  setShortcutRecorderArmed,
} from "@/lib/keyboard-shortcuts"

import { writeVoiceDevicePrefs } from "./device-prefs"
import { useVoiceShortcut } from "./shortcut"
import type { ComposerVoice } from "./use-composer-voice"

let clock = 1_000

function Composer({
  voice,
  name = "one",
  hidden = false,
}: {
  voice: ComposerVoice
  name?: string
  hidden?: boolean
}) {
  const ref = useRef<HTMLDivElement>(null)
  useVoiceShortcut(voice, ref)
  return (
    <div ref={ref} style={hidden ? { visibility: "hidden" } : undefined}>
      <textarea aria-label={name} />
    </div>
  )
}

const CHORD = { key: "D", code: "KeyD", metaKey: true, shiftKey: true }

/** `false`: the press was taken. */
const press = (
  init: KeyboardEventInit = {},
  target: Element | Document = document.body
) => fireEvent.keyDown(target, { ...CHORD, ...init })
const letGo = (key: string, code: string) =>
  fireEvent.keyUp(document.body, { key, code })

function setup(changes: Partial<ComposerVoice> = {}) {
  const voice = fakeVoice(changes)
  const view = render(<Composer voice={voice} />)
  return {
    voice,
    /** The same dictation, further on. */
    now: (next: Partial<ComposerVoice>) =>
      view.rerender(<Composer voice={{ ...voice, ...next }} />),
    unmount: view.unmount,
  }
}

const focus = (name: string) =>
  act(() => screen.getByLabelText(name, { selector: "textarea" }).focus())

beforeEach(() => {
  clock = 1_000
  vi.spyOn(performance, "now").mockImplementation(() => clock)
  window.localStorage.clear()
})

afterEach(() => {
  cleanup()
  setShortcutRecorderArmed(false)
  vi.restoreAllMocks()
})

describe("automatic", () => {
  it("a tap starts, and the next one ends", () => {
    const { voice, now } = setup()
    expect(press()).toBe(false)
    expect(voice.start).toHaveBeenCalledOnce()
    now({ phase: "recording" })
    clock += 299
    letGo("d", "KeyD")
    expect(voice.finish).not.toHaveBeenCalled()
    clock += 5_000
    press()
    expect(voice.finish).toHaveBeenCalledOnce()
    // Held or not, that press was the end.
    clock += 5_000
    letGo("d", "KeyD")
    expect(voice.finish).toHaveBeenCalledOnce()
    expect(voice.start).toHaveBeenCalledOnce()
  })

  it("held, letting go ends it", () => {
    const { voice, now } = setup()
    press()
    now({ phase: "recording" })
    clock += 300
    letGo("d", "KeyD")
    expect(voice.finish).toHaveBeenCalledOnce()
  })

  it.each([
    ["Meta", "MetaLeft"],
    ["Shift", "ShiftLeft"],
  ])(
    "letting go of %s ends it: macOS may not tell of the letter",
    (...keys) => {
      const { voice, now } = setup()
      press()
      now({ phase: "recording" })
      clock += 1_000
      letGo("Alt", "AltLeft")
      expect(voice.finish).not.toHaveBeenCalled()
      letGo(...keys)
      expect(voice.finish).toHaveBeenCalledOnce()
    }
  )

  it("the window losing the focus ends a hold", () => {
    const { voice, now } = setup()
    press()
    now({ phase: "recording" })
    clock += 1_000
    fireEvent.blur(window)
    expect(voice.finish).toHaveBeenCalledOnce()
    letGo("d", "KeyD")
    expect(voice.finish).toHaveBeenCalledOnce()
  })
})

describe("the other modes", () => {
  it("hold: however short, letting go ends it", () => {
    writeVoiceDevicePrefs({ shortcutMode: "hold" })
    const { voice } = setup()
    press()
    // Not even drawn as started yet.
    clock += 10
    letGo("d", "KeyD")
    expect(voice.start).toHaveBeenCalledOnce()
    expect(voice.finish).toHaveBeenCalledOnce()
  })

  it("hold: a release that never came does not cost the next press", () => {
    writeVoiceDevicePrefs({ shortcutMode: "hold" })
    const { voice, now } = setup()
    press()
    now({ phase: "recording" })
    press()
    expect(voice.finish).toHaveBeenCalledOnce()
    now({ phase: "idle" })
    press()
    expect(voice.start).toHaveBeenCalledTimes(2)
  })

  it("press to start and finish: letting go means nothing", () => {
    writeVoiceDevicePrefs({ shortcutMode: "toggle" })
    const { voice, now } = setup()
    press()
    now({ phase: "recording" })
    clock += 5_000
    letGo("d", "KeyD")
    fireEvent.blur(window)
    expect(voice.finish).not.toHaveBeenCalled()
    press()
    expect(voice.finish).toHaveBeenCalledOnce()
  })
})

describe("what a press does", () => {
  it("repeats of a held key are taken and do nothing", () => {
    const { voice, now } = setup()
    press()
    now({ phase: "recording" })
    expect(press({ repeat: true })).toBe(false)
    expect(voice.finish).not.toHaveBeenCalled()
    // The recording ended by itself, the keys are still down.
    now({ phase: "idle" })
    press({ repeat: true })
    expect(voice.start).toHaveBeenCalledOnce()
  })

  it("ends one that is still starting", () => {
    const { voice } = setup({ phase: "starting" })
    press()
    expect(voice.finish).toHaveBeenCalledOnce()
  })

  it.each(["transcribing", "polishing"] as const)(
    "nothing while %s",
    (phase) => {
      const { voice } = setup({ phase })
      press()
      expect(voice.start).not.toHaveBeenCalled()
      expect(voice.finish).not.toHaveBeenCalled()
    }
  )

  it("after an error, tries again with the audio there still is", () => {
    const { voice, now } = setup({ phase: "error", canRetry: true })
    press()
    expect(voice.retry).toHaveBeenCalledOnce()
    expect(voice.start).not.toHaveBeenCalled()
    now({ canRetry: false })
    press()
    expect(voice.start).toHaveBeenCalledOnce()
  })

  it("starts nothing in a composer that takes no input", () => {
    const { voice } = setup({ disabled: true })
    press()
    expect(voice.start).not.toHaveBeenCalled()
  })

  it("letting go does not end the first-use panel's visit", () => {
    const { voice, now } = setup()
    press()
    now({ setupOpen: true })
    clock += 1_000
    letGo("d", "KeyD")
    expect(voice.finish).not.toHaveBeenCalled()
  })

  it("follows the shortcut settings", () => {
    window.localStorage.setItem(
      SHORTCUTS_STORAGE_KEY,
      JSON.stringify({ voice_input: "alt+v" })
    )
    const { voice } = setup()
    expect(press()).toBe(true)
    fireEvent.keyDown(document.body, { key: "√", code: "KeyV", altKey: true })
    expect(voice.start).toHaveBeenCalledOnce()
  })
})

describe("whose key it is", () => {
  it("the input method's while composing", () => {
    const { voice } = setup()
    press({ isComposing: true })
    press({ keyCode: 229 } as KeyboardEventInit)
    expect(voice.start).not.toHaveBeenCalled()
  })

  it("the recorder's while a shortcut is being recorded", () => {
    const { voice } = setup()
    setShortcutRecorderArmed(true)
    press()
    expect(voice.start).not.toHaveBeenCalled()
  })

  it("whoever took it before", () => {
    const { voice } = setup()
    const take = (event: Event) => event.preventDefault()
    window.addEventListener("keydown", take, true)
    press()
    window.removeEventListener("keydown", take, true)
    expect(voice.start).not.toHaveBeenCalled()
  })

  it("a focused terminal's when it is a Ctrl chord", () => {
    const voice = fakeVoice()
    render(
      <>
        <Composer voice={voice} />
        <div data-terminal-panel-region="true">
          <input aria-label="terminal" />
        </div>
      </>
    )
    const terminal = screen.getByLabelText("terminal")
    expect(press({ metaKey: false, ctrlKey: true }, terminal)).toBe(true)
    expect(voice.start).not.toHaveBeenCalled()
    press({}, terminal)
    expect(voice.start).toHaveBeenCalledOnce()
  })
})

describe("which composer", () => {
  const one = fakeVoice()
  const two = fakeVoice()
  const show = (children: ReactNode) => render(<>{children}</>)
  const starts = () => [
    vi.mocked(one.start).mock.calls.length,
    vi.mocked(two.start).mock.calls.length,
  ]
  beforeEach(() => {
    for (const voice of [one, two]) {
      vi.mocked(voice.start).mockClear()
      vi.mocked(voice.finish).mockClear()
    }
  })

  it("the one with the focus, then the last that had it", () => {
    show(
      <>
        <Composer voice={one} name="one" />
        <Composer voice={two} name="two" />
        <button>elsewhere</button>
      </>
    )
    // Two on screen, and nothing to tell which.
    expect(press()).toBe(true)
    expect(starts()).toEqual([0, 0])
    focus("two")
    press()
    expect(starts()).toEqual([0, 1])
    act(() => screen.getByText("elsewhere").focus())
    press()
    expect(starts()).toEqual([0, 2])
  })

  it("not the last one that had it once it is hidden", () => {
    const view = show(
      <>
        <Composer voice={one} name="one" />
        <Composer voice={two} name="two" />
      </>
    )
    focus("one")
    act(() => screen.getByLabelText("one").blur())
    view.rerender(
      <>
        <Composer voice={one} name="one" hidden />
        <Composer voice={two} name="two" />
      </>
    )
    press()
    expect(starts()).toEqual([0, 1])
  })

  it("none behind an open dialog, or with voice input off", () => {
    show(
      <>
        <div aria-hidden="true">
          <Composer voice={one} name="one" />
        </div>
        <Composer voice={{ ...two, visible: false }} name="two" />
      </>
    )
    expect(press()).toBe(true)
    expect(starts()).toEqual([0, 0])
  })

  it("before all, the one that is dictating", () => {
    show(
      <>
        <Composer voice={{ ...one, phase: "recording" }} name="one" hidden />
        <Composer voice={two} name="two" />
      </>
    )
    focus("two")
    press()
    expect(one.finish).toHaveBeenCalledOnce()
    expect(starts()).toEqual([0, 0])
  })

  it("one that only waits for its text does not keep the others", () => {
    show(
      <>
        <Composer voice={{ ...one, phase: "transcribing" }} name="one" />
        <Composer voice={two} name="two" />
      </>
    )
    focus("two")
    press()
    expect(starts()).toEqual([0, 1])
  })

  it("lets go of the keys and the page with the last composer", () => {
    const { voice, unmount } = setup()
    press()
    unmount()
    clock += 1_000
    letGo("d", "KeyD")
    expect(voice.finish).not.toHaveBeenCalled()
    expect(press()).toBe(true)
  })
})
