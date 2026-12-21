import { afterEach, describe, expect, it } from "vitest"

import { composerOpenShape, textWraps } from "./composer-frame"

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
