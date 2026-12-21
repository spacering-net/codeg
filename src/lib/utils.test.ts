import type { MouseEvent } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { handleMiddleClickClose } from "./utils"

function mouseEventWithButton(button: number) {
  const preventDefault = vi.fn()
  const event = { button, preventDefault } as unknown as MouseEvent
  return { event, preventDefault }
}

/** Dispatch a real, cancelable mouse event; returns whether it was prevented. */
function dispatchMouse(type: "mousedown" | "mouseup", button: number) {
  const event = new window.MouseEvent(type, {
    button,
    bubbles: true,
    cancelable: true,
  })
  document.body.dispatchEvent(event)
  return event.defaultPrevented
}

describe("handleMiddleClickClose", () => {
  // Any guard a test left armed ends at the next press.
  afterEach(() => {
    dispatchMouse("mousedown", 0)
  })

  it("closes and prevents default on middle-click (button 1)", () => {
    const onClose = vi.fn()
    const { event, preventDefault } = mouseEventWithButton(1)

    handleMiddleClickClose(event, onClose)

    expect(onClose).toHaveBeenCalledTimes(1)
    expect(preventDefault).toHaveBeenCalledTimes(1)
  })

  it("ignores left-click (button 0)", () => {
    const onClose = vi.fn()
    const { event, preventDefault } = mouseEventWithButton(0)

    handleMiddleClickClose(event, onClose)

    expect(onClose).not.toHaveBeenCalled()
    expect(preventDefault).not.toHaveBeenCalled()
    expect(dispatchMouse("mouseup", 1)).toBe(false)
  })

  it("ignores right-click (button 2) so the context menu still opens", () => {
    const onClose = vi.fn()
    const { event, preventDefault } = mouseEventWithButton(2)

    handleMiddleClickClose(event, onClose)

    expect(onClose).not.toHaveBeenCalled()
    expect(preventDefault).not.toHaveBeenCalled()
  })

  // Linux pastes the primary selection on the middle *release*, into the
  // composer that took focus when the tab closed (issue #1527).
  it("prevents the release of the press that closed the tab, once", () => {
    handleMiddleClickClose(mouseEventWithButton(1).event, vi.fn())

    expect(dispatchMouse("mouseup", 1)).toBe(true)
    // A later, deliberate middle-click paste goes through.
    expect(dispatchMouse("mousedown", 1)).toBe(false)
    expect(dispatchMouse("mouseup", 1)).toBe(false)
  })

  it("leaves other buttons' releases alone while waiting", () => {
    handleMiddleClickClose(mouseEventWithButton(1).event, vi.fn())

    expect(dispatchMouse("mouseup", 0)).toBe(false)
    expect(dispatchMouse("mouseup", 1)).toBe(true)
  })

  it("stops waiting at the next press when the release was missed", () => {
    handleMiddleClickClose(mouseEventWithButton(1).event, vi.fn())

    // Button released outside the window: no mouseup reached the page.
    dispatchMouse("mousedown", 1)
    expect(dispatchMouse("mouseup", 1)).toBe(false)
  })

  it("re-arms for each close without stacking listeners", () => {
    handleMiddleClickClose(mouseEventWithButton(1).event, vi.fn())
    handleMiddleClickClose(mouseEventWithButton(1).event, vi.fn())

    expect(dispatchMouse("mouseup", 1)).toBe(true)
    expect(dispatchMouse("mouseup", 1)).toBe(false)
  })
})
