import { useRef } from "react"
import { act, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  useTouchMenuGuard,
  useTouchSelectionMenuGuard,
} from "./use-touch-selection-menu-guard"

/**
 * jsdom has no PointerEvent, so build MouseEvents and attach `pointerType`
 * (same pattern as use-long-press-to-open-menu.test.tsx).
 */
function pointer(
  type: "pointerdown" | "pointerup",
  target: Element,
  pointerType: "mouse" | "touch" | "pen"
) {
  const event = new MouseEvent(type, {
    bubbles: true,
    cancelable: true,
    button: pointerType === "mouse" ? 2 : 0,
  })
  Object.defineProperty(event, "pointerType", { value: pointerType })
  act(() => {
    target.dispatchEvent(event)
  })
}

/** Whether the page left the event to the system, whose bubble it brings up. */
function contextMenu(target: Element): boolean {
  let left = true
  act(() => {
    left = target.dispatchEvent(
      new MouseEvent("contextmenu", {
        bubbles: true,
        cancelable: true,
        button: 2,
      })
    )
  })
  return left
}

function selectText(node: Node) {
  const range = document.createRange()
  range.selectNodeContents(node)
  const selection = window.getSelection()!
  selection.removeAllRanges()
  selection.addRange(range)
}

function Panel({ guarded }: { guarded: boolean }) {
  const containerRef = useRef<HTMLDivElement | null>(null)
  const guard = useTouchSelectionMenuGuard(containerRef)
  const rootProps = guarded
    ? { open: guard.open, onOpenChange: guard.onOpenChange }
    : {}
  return (
    <ContextMenu {...rootProps}>
      <ContextMenuTrigger asChild>
        <div
          ref={containerRef}
          data-testid="panel"
          {...(guarded ? guard.triggerProps : null)}
        >
          <p data-testid="text">some transcript text</p>
          <div data-testid="blank" />
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem>New conversation</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  )
}

const menuItem = () => screen.queryByText("New conversation")

describe("useTouchSelectionMenuGuard", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    window.getSelection()?.removeAllRanges()
    vi.useRealTimers()
  })

  /** Touch long-press on text: browser selects the word, then holds on. */
  function longPressText(text: Element) {
    pointer("pointerdown", text, "touch")
    selectText(text)
    act(() => {
      vi.advanceTimersByTime(700)
    })
  }

  it("without the guard, a touch long-press on text opens the menu over the selection (the bug)", () => {
    render(<Panel guarded={false} />)
    longPressText(screen.getByTestId("text"))
    expect(menuItem()).not.toBeNull()
  })

  it("does not open the menu on Radix's touch long-press timer when text got selected", () => {
    render(<Panel guarded />)
    longPressText(screen.getByTestId("text"))
    expect(menuItem()).toBeNull()
  })

  it("does not open the menu on Android's native contextmenu after a touch selection", () => {
    render(<Panel guarded />)
    const text = screen.getByTestId("text")
    pointer("pointerdown", text, "touch")
    selectText(text)
    expect(contextMenu(text)).toBe(true)
    expect(menuItem()).toBeNull()
  })

  it("still opens on a touch long-press over blank space with nothing selected", () => {
    render(<Panel guarded />)
    pointer("pointerdown", screen.getByTestId("blank"), "touch")
    act(() => {
      vi.advanceTimersByTime(700)
    })
    expect(menuItem()).not.toBeNull()
  })

  it("still opens on a mouse right-click, even over selected text", () => {
    render(<Panel guarded />)
    const text = screen.getByTestId("text")
    selectText(text)
    pointer("pointerdown", text, "mouse")
    expect(contextMenu(text)).toBe(false)
    expect(menuItem()).not.toBeNull()
  })

  it("ignores a selection outside the trigger", () => {
    const outside = document.createElement("p")
    outside.textContent = "elsewhere"
    document.body.appendChild(outside)
    try {
      render(<Panel guarded />)
      pointer("pointerdown", screen.getByTestId("blank"), "touch")
      selectText(outside)
      act(() => {
        vi.advanceTimersByTime(700)
      })
      expect(menuItem()).not.toBeNull()
    } finally {
      outside.remove()
    }
  })
})

describe("useTouchMenuGuard", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  const always = () => true

  function Field({ onOpenChange }: { onOpenChange: (open: boolean) => void }) {
    const guard = useTouchMenuGuard(always, onOpenChange)
    return (
      <ContextMenu open={guard.open} onOpenChange={guard.onOpenChange}>
        <ContextMenuTrigger asChild>
          <div data-testid="field" {...guard.triggerProps}>
            <p data-testid="own">text</p>
            <ContextMenu>
              <ContextMenuTrigger asChild>
                <span data-testid="nested">chip</span>
              </ContextMenuTrigger>
              <ContextMenuContent>
                <ContextMenuItem>Of the chip</ContextMenuItem>
              </ContextMenuContent>
            </ContextMenu>
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent>
          <ContextMenuItem>Of the field</ContextMenuItem>
        </ContextMenuContent>
      </ContextMenu>
    )
  }

  it.each(["touch", "pen"] as const)("leaves a %s to the system", (kind) => {
    const heard = vi.fn()
    render(<Field onOpenChange={heard} />)
    const own = screen.getByTestId("own")
    pointer("pointerdown", own, kind)
    expect(contextMenu(own)).toBe(true)
    act(() => {
      vi.advanceTimersByTime(700)
    })
    expect(screen.queryByText("Of the field")).toBeNull()
    expect(heard).not.toHaveBeenCalled()
  })

  it("opens for the mouse, and says so", () => {
    const heard = vi.fn()
    render(<Field onOpenChange={heard} />)
    const own = screen.getByTestId("own")
    pointer("pointerdown", own, "mouse")
    expect(contextMenu(own)).toBe(false)
    expect(screen.queryByText("Of the field")).not.toBeNull()
    expect(heard).toHaveBeenCalledWith(true)
  })

  it("opens for the keyboard after a touch", () => {
    render(<Field onOpenChange={vi.fn()} />)
    const own = screen.getByTestId("own")
    pointer("pointerdown", own, "touch")
    pointer("pointerup", own, "touch")
    act(() => {
      own.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "F10",
          shiftKey: true,
          bubbles: true,
        })
      )
    })
    expect(contextMenu(own)).toBe(false)
    expect(screen.queryByText("Of the field")).not.toBeNull()
  })

  it("doesn't stop a menu within it", () => {
    render(<Field onOpenChange={vi.fn()} />)
    const nested = screen.getByTestId("nested")
    pointer("pointerdown", nested, "touch")
    contextMenu(nested)
    expect(screen.queryByText("Of the chip")).not.toBeNull()
    expect(screen.queryByText("Of the field")).toBeNull()
  })
})
