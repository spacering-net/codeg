import { act, render } from "@testing-library/react"
import { createRef } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  RichComposer,
  type RichComposerHandle,
} from "@/components/chat/composer/rich-composer"
import { installPrimarySelectionPaste } from "./primary-selection-paste"

// jsdom has neither a constructible DataTransfer nor a ClipboardEvent that
// keeps `clipboardData`; these stand in for WebKitGTK's.
class FakeDataTransfer {
  private readonly data = new Map<string, string>()
  readonly files = [] as unknown as FileList
  readonly items = [] as unknown as DataTransferItemList
  get types(): string[] {
    return [...this.data.keys()]
  }
  setData(type: string, value: string) {
    this.data.set(type, value)
  }
  getData(type: string): string {
    return this.data.get(type) ?? ""
  }
  clearData() {
    this.data.clear()
  }
}

class FakeClipboardEvent extends Event {
  readonly clipboardData: DataTransfer | null
  constructor(type: string, init?: ClipboardEventInit) {
    super(type, init)
    this.clipboardData = init?.clipboardData ?? null
  }
}

const CLIPBOARD = "CLIPBOARD_TEXT"
const PRIMARY = "PRIMARY_TEXT"

/**
 * What WebKitGTK does on a middle click in an editable: the page's `mouseup`
 * for button 1, then — in the same task — a `paste` whose `clipboardData`
 * holds the CLIPBOARD, not the PRIMARY selection it is about to insert.
 */
function middleClickPaste(target: EventTarget): ClipboardEvent {
  target.dispatchEvent(
    new MouseEvent("mouseup", { button: 1, bubbles: true, cancelable: true })
  )
  return keyboardPaste(target)
}

/** A paste with no middle click before it (Ctrl+V, a menu's Paste). */
function keyboardPaste(target: EventTarget): ClipboardEvent {
  const data = new DataTransfer()
  data.setData("text/plain", CLIPBOARD)
  const event = new ClipboardEvent("paste", {
    clipboardData: data,
    bubbles: true,
    cancelable: true,
  })
  target.dispatchEvent(event)
  return event
}

/** Let `readPrimary` resolve and the re-dispatch run. */
async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

let uninstall: (() => void) | null = null
let execCommand: ReturnType<typeof vi.fn>

beforeEach(() => {
  vi.stubGlobal("DataTransfer", FakeDataTransfer)
  vi.stubGlobal("ClipboardEvent", FakeClipboardEvent)
  execCommand = vi.fn(() => true)
  // jsdom has no execCommand at all.
  Object.defineProperty(document, "execCommand", {
    configurable: true,
    value: execCommand,
  })
})

afterEach(() => {
  uninstall?.()
  uninstall = null
  vi.unstubAllGlobals()
  vi.useRealTimers()
  document.body.innerHTML = ""
})

function install(readPrimary: () => Promise<string | null>) {
  uninstall = installPrimarySelectionPaste(window, readPrimary)
}

function field(): HTMLTextAreaElement {
  const el = document.createElement("textarea")
  document.body.appendChild(el)
  el.focus()
  return el
}

describe("installPrimarySelectionPaste", () => {
  it("hands an editor that pastes clipboardData itself the PRIMARY text", async () => {
    install(async () => PRIMARY)
    const el = field()
    const seen: string[] = []
    el.addEventListener("paste", (e) => {
      seen.push(e.clipboardData?.getData("text/plain") ?? "")
      e.preventDefault()
    })

    const original = middleClickPaste(el)
    expect(original.defaultPrevented).toBe(true)
    // The CLIPBOARD-carrying original never reaches the editor.
    expect(seen).toEqual([])

    await settle()
    expect(seen).toEqual([PRIMARY])
    // The editor cancelled the re-dispatch: it pasted, nothing more to do.
    expect(execCommand).not.toHaveBeenCalled()
  })

  it("inserts the PRIMARY text itself into a field nobody pastes for", async () => {
    install(async () => PRIMARY)
    middleClickPaste(field())
    await settle()
    expect(execCommand).toHaveBeenCalledWith("insertText", false, PRIMARY)
  })

  it("does not paste twice into a handler that stops the paste without cancelling it", async () => {
    // xterm.js: `stopPropagation()` and send the text, no `preventDefault()`.
    install(async () => PRIMARY)
    const el = field()
    const sent: string[] = []
    el.addEventListener("paste", (e) => {
      e.stopPropagation()
      sent.push(e.clipboardData?.getData("text/plain") ?? "")
    })
    middleClickPaste(el)
    await settle()
    expect(sent).toEqual([PRIMARY])
    expect(execCommand).not.toHaveBeenCalled()
  })

  it("leaves a paste with no middle click before it alone", async () => {
    const readPrimary = vi.fn(async () => PRIMARY)
    install(readPrimary)
    const el = field()
    const seen: string[] = []
    el.addEventListener("paste", (e) =>
      seen.push(e.clipboardData?.getData("text/plain") ?? "")
    )
    const event = keyboardPaste(el)
    expect(event.defaultPrevented).toBe(false)
    expect(seen).toEqual([CLIPBOARD])
    await settle()
    expect(readPrimary).not.toHaveBeenCalled()
  })

  it("ignores the other mouse buttons", async () => {
    const readPrimary = vi.fn(async () => PRIMARY)
    install(readPrimary)
    const el = field()
    el.dispatchEvent(new MouseEvent("mouseup", { button: 0, bubbles: true }))
    expect(keyboardPaste(el).defaultPrevented).toBe(false)
    expect(readPrimary).not.toHaveBeenCalled()
  })

  it("claims only the paste the middle click caused", async () => {
    vi.useFakeTimers()
    const readPrimary = vi.fn(async () => PRIMARY)
    install(readPrimary)
    const el = field()
    // A middle release that pasted nothing (not over an editable)…
    el.dispatchEvent(new MouseEvent("mouseup", { button: 1, bubbles: true }))
    vi.advanceTimersByTime(1000)
    // …does not turn a later Ctrl+V into a PRIMARY paste.
    expect(keyboardPaste(el).defaultPrevented).toBe(false)
    // Nor does one claim cover the next paste.
    middleClickPaste(el)
    expect(keyboardPaste(el).defaultPrevented).toBe(false)
    expect(readPrimary).toHaveBeenCalledTimes(1)
  })

  it("pastes nothing when nothing is selected anywhere", async () => {
    install(async () => null)
    const el = field()
    const seen: string[] = []
    el.addEventListener("paste", (e) =>
      seen.push(e.clipboardData?.getData("text/plain") ?? "")
    )
    middleClickPaste(el)
    await settle()
    expect(seen).toEqual([])
    expect(execCommand).not.toHaveBeenCalled()
  })

  it("falls back to the offered text when PRIMARY cannot be read", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    install(async () => {
      throw new Error("no display")
    })
    middleClickPaste(field())
    await settle()
    expect(execCommand).toHaveBeenCalledWith("insertText", false, CLIPBOARD)
    warn.mockRestore()
  })

  it("drops the paste when focus moved on while PRIMARY was read", async () => {
    let answer: (text: string) => void = () => {}
    install(() => new Promise<string>((resolve) => (answer = resolve)))
    const el = field()
    middleClickPaste(el)
    field() // focus moves to another field
    answer(PRIMARY)
    await settle()
    expect(execCommand).not.toHaveBeenCalled()
  })
})

describe("middle-click paste into the chat composer", () => {
  async function mountComposer() {
    const ref = createRef<RichComposerHandle>()
    render(<RichComposer ref={ref} />)
    await act(async () => {})
    act(() => ref.current?.focus())
    const dom = ref.current?.getEditor()?.view.dom as HTMLElement
    return { ref, dom }
  }

  it("inserts the CLIPBOARD on its own — the reported bug", async () => {
    const { ref, dom } = await mountComposer()
    act(() => {
      middleClickPaste(dom)
    })
    expect(ref.current?.getText()).toBe(CLIPBOARD)
  })

  it("inserts the PRIMARY selection with the claim installed", async () => {
    install(async () => PRIMARY)
    const { ref, dom } = await mountComposer()
    act(() => {
      middleClickPaste(dom)
    })
    await settle()
    expect(ref.current?.getText()).toBe(PRIMARY)
    expect(execCommand).not.toHaveBeenCalled()
  })
})
