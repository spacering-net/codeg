import { act, renderHook } from "@testing-library/react"
import { Editor } from "@tiptap/core"
import { afterEach, describe, expect, it } from "vitest"

import {
  COMPOSER_TEXT_INSET,
  COMPOSER_TEXT_OPEN,
  composerOpenShape,
  textWraps,
  useTextWrapped,
} from "./composer-frame"
import { buildComposerExtensions } from "./editor-config"

it("starts the open text where the voice bar's words start", () => {
  expect(COMPOSER_TEXT_OPEN.split(" ")).toContain(
    `[&_.codeg-composer-scroll]:${COMPOSER_TEXT_INSET}`
  )
})

describe("composerOpenShape", () => {
  it("names only the rows given, each across every column, the buttons last", () => {
    expect(
      composerOpenShape(
        "auto auto minmax(0,1fr) auto",
        [false, "editor"],
        "plus ext capsule send"
      )
    ).toEqual({
      areas: '"editor editor editor editor" "plus ext capsule send"',
      columns: "auto auto minmax(0,1fr) auto",
    })
    expect(
      composerOpenShape(
        "auto minmax(0,1fr) auto",
        ["quote", null, "editor"],
        "plus . send"
      ).areas
    ).toBe('"quote quote quote" "editor editor editor" "plus . send"')
  })
})

describe("textWraps", () => {
  afterEach(() => {
    document.body.innerHTML = ""
  })

  /** A one-paragraph editor whose paragraph is `layout` px tall in CSS
   *  pixels, drawn at `drawn` px on screen (a zoomed canvas). */
  function editorWith(layout: number, drawn: number): HTMLElement {
    const dom = document.createElement("div")
    dom.style.lineHeight = "22px"
    const p = document.createElement("p")
    p.textContent = "text"
    Object.defineProperty(p, "offsetHeight", { value: layout })
    p.getBoundingClientRect = () => ({ height: drawn, width: 0 }) as DOMRect
    dom.appendChild(p)
    document.body.appendChild(dom)
    return dom
  }

  it("reads the line in CSS pixels, whatever the zoom draws it at", () => {
    // One line at 150%: 33px on screen, still one line.
    expect(textWraps(editorWith(22, 33))).toBe(false)
    // Two lines at 60%: 26.4px on screen, still two.
    expect(textWraps(editorWith(44, 26.4))).toBe(true)
  })

  it("counts a second paragraph as a second line", () => {
    const dom = editorWith(22, 22)
    dom.appendChild(document.createElement("p"))
    expect(textWraps(dom)).toBe(true)
  })
})

describe("useTextWrapped, a line with less room while blank", () => {
  afterEach(() => {
    document.body.innerHTML = ""
  })

  /** An editor on a line drawn blank, whose text will take `height` px on it
   *  and once the line is drawn for the text. */
  function renderBlank(height: { blank: number; text: number }) {
    let drawn = true
    const dom = document.createElement("div")
    dom.style.lineHeight = "22px"
    const p = document.createElement("p")
    Object.defineProperty(p, "offsetHeight", {
      get: () => (drawn ? height.blank : height.text),
    })
    dom.appendChild(p)
    document.body.appendChild(dom)
    const listeners = new Set<() => void>()
    const editor = {
      view: { dom },
      isEmpty: true,
      on: (_: "update", fn: () => void) => listeners.add(fn),
      off: (_: "update", fn: () => void) => listeners.delete(fn),
    }
    const ref = { current: { getEditor: () => editor } }
    const now = () => editor.isEmpty
    const view = renderHook(
      (props: { drawn: boolean }) =>
        useTextWrapped(ref, true, false, { drawn: props.drawn, now }),
      { initialProps: { drawn: true } }
    )
    return {
      wrapped: () => view.result.current,
      type: () =>
        act(() => {
          editor.isEmpty = false
          listeners.forEach((fn) => fn())
        }),
      // The host draws the line for the text: the chip down to its icon.
      redraw: () => {
        drawn = false
        view.rerender({ drawn: false })
      },
    }
  }

  it("stays one line for a phrase that fits once the line is drawn for it", () => {
    const box = renderBlank({ blank: 44, text: 22 })
    box.type()
    expect(box.wrapped()).toBe(false)
    box.redraw()
    expect(box.wrapped()).toBe(false)
  })

  it("opens for one that wraps there too, in the render that draws it", () => {
    const box = renderBlank({ blank: 44, text: 44 })
    box.type()
    box.redraw()
    expect(box.wrapped()).toBe(true)
  })
})

describe("useTextWrapped, blank paragraphs only", () => {
  let editor: Editor | null = null
  afterEach(() => {
    editor?.destroy()
    editor = null
    document.body.innerHTML = ""
  })

  /** The composer's own editor, blank: Tiptap calls it empty however many
   *  blank paragraphs it holds (Enter on an Android keyboard makes them). */
  function renderEditor(blank?: { drawn: boolean; now: () => boolean }) {
    const element = document.createElement("div")
    document.body.appendChild(element)
    const ed = new Editor({ element, extensions: buildComposerExtensions() })
    editor = ed
    const ref = { current: { getEditor: () => ed } }
    const view = renderHook(() => useTextWrapped(ref, true, false, blank))
    return { ed, wrapped: () => view.result.current }
  }

  it.each([
    ["a line of one width", undefined],
    ["a line drawn blank", { drawn: true, now: () => true }],
  ])("opens for them and folds once they are gone, on %s", (_, blank) => {
    const { ed, wrapped } = renderEditor(blank)
    expect(wrapped()).toBe(false)

    act(() => void ed.chain().splitBlock().splitBlock().run())
    expect(ed.state.doc.childCount).toBe(3)
    expect(ed.isEmpty).toBe(true)
    expect(wrapped()).toBe(true)

    // Down to two: still more than one line.
    act(() => void ed.commands.joinBackward())
    expect(ed.state.doc.childCount).toBe(2)
    expect(wrapped()).toBe(true)

    act(() => void ed.commands.joinBackward())
    expect(ed.state.doc.childCount).toBe(1)
    expect(wrapped()).toBe(false)
  })
})
