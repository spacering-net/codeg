import { describe, expect, it } from "vitest"

import {
  BROWSER_ADDRESS_FOCUS_EVENT,
  claimBrowserAddressFocus,
  requestBrowserAddressFocus,
} from "@/lib/browser/browser-address-focus"

describe("asking the address bar for the keyboard", () => {
  it("reports that nobody answered when no bar is on screen", () => {
    expect(requestBrowserAddressFocus()).toBe(false)
  })

  it("reports the answer when a bar claims the ask", () => {
    const listener = (event: Event) => {
      claimBrowserAddressFocus(event)
    }
    window.addEventListener(BROWSER_ADDRESS_FOCUS_EVENT, listener)
    try {
      expect(requestBrowserAddressFocus()).toBe(true)
    } finally {
      window.removeEventListener(BROWSER_ADDRESS_FOCUS_EVENT, listener)
    }
  })

  it("lets only the first mounted bar answer one ask", () => {
    // A transcript drawer and a file column can both be showing a browser at
    // the same time; the second must not take the caret back.
    let firstAnswer = false
    let secondAnswer = false
    const first = (event: Event) => {
      firstAnswer = claimBrowserAddressFocus(event)
    }
    const second = (event: Event) => {
      secondAnswer = claimBrowserAddressFocus(event)
    }
    window.addEventListener(BROWSER_ADDRESS_FOCUS_EVENT, first)
    window.addEventListener(BROWSER_ADDRESS_FOCUS_EVENT, second)
    try {
      requestBrowserAddressFocus()
    } finally {
      window.removeEventListener(BROWSER_ADDRESS_FOCUS_EVENT, first)
      window.removeEventListener(BROWSER_ADDRESS_FOCUS_EVENT, second)
    }
    expect(firstAnswer).toBe(true)
    expect(secondAnswer).toBe(false)
  })

  it("answers the next ask anew", () => {
    const seen: boolean[] = []
    const listener = (event: Event) => {
      seen.push(claimBrowserAddressFocus(event))
    }
    window.addEventListener(BROWSER_ADDRESS_FOCUS_EVENT, listener)
    try {
      requestBrowserAddressFocus()
      requestBrowserAddressFocus()
    } finally {
      window.removeEventListener(BROWSER_ADDRESS_FOCUS_EVENT, listener)
    }
    expect(seen).toEqual([true, true])
  })
})
