import { describe, expect, it } from "vitest"

import { readKeyboardInset } from "./use-keyboard-inset"

function win(extra: Record<string, unknown>): Window {
  return {
    innerHeight: 800,
    visualViewport: null,
    ...extra,
  } as unknown as Window
}

describe("readKeyboardInset", () => {
  it("is what the visual viewport leaves of the layout one", () => {
    expect(
      readKeyboardInset(win({ visualViewport: { height: 500, offsetTop: 0 } }))
    ).toBe(300)
    // Scrolled while the keyboard is up.
    expect(
      readKeyboardInset(win({ visualViewport: { height: 500, offsetTop: 40 } }))
    ).toBe(260)
  })

  it("is never negative, and 0 with no visual viewport", () => {
    expect(
      readKeyboardInset(win({ visualViewport: { height: 820, offsetTop: 0 } }))
    ).toBe(0)
    expect(readKeyboardInset(win({}))).toBe(0)
  })

  it("takes a native wrapper's figure first", () => {
    expect(
      readKeyboardInset(
        win({
          __codegShell: { keyboardInset: 291.6 },
          visualViewport: { height: 500, offsetTop: 0 },
        })
      )
    ).toBe(292)
  })
})
