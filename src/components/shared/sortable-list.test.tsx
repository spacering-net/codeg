import { act, fireEvent, render, screen } from "@testing-library/react"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { SortableItem, SortableList } from "./sortable-list"

type Props = Record<string, unknown> & { children?: ReactNode }

// What decides whether motion measures and slides the rows.
const given = vi.hoisted(() => ({
  drag: null as unknown,
  layout: null as unknown,
}))
const start = vi.hoisted(() => vi.fn())

vi.mock("motion/react", () => ({
  Reorder: {
    Group: ({ children, "aria-label": label }: Props) => (
      <ul aria-label={label as string}>{children}</ul>
    ),
    Item: ({ children, drag, layoutDependency, className, ...rest }: Props) => {
      given.drag = drag
      given.layout = layoutDependency
      return (
        <li
          className={className as string}
          data-held={rest["data-held"] as boolean | undefined}
        >
          {children}
        </li>
      )
    },
  },
  useDragControls: () => ({ start }),
}))

const onMove = vi.fn()

function show() {
  render(
    <SortableList order={["a"]} onReorder={() => {}} aria-label="Rows">
      <SortableItem
        id="a"
        handle={{ label: "Move A", title: "Drag" }}
        onDrop={() => {}}
        onMove={onMove}
      >
        {(handle) => <div>{handle} A</div>}
      </SortableItem>
    </SortableList>
  )
  return screen.getByRole("button", { name: "Move A" })
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.clearAllMocks()
})
afterEach(() => vi.useRealTimers())

describe("a sortable list", () => {
  it("has motion look after its rows only while one is in hand", () => {
    const handle = show()
    expect(given).toEqual({ drag: false, layout: false })

    fireEvent.pointerDown(handle)
    expect(start).toHaveBeenCalledTimes(1)
    expect(given).toEqual({ drag: "y", layout: true })
    expect(screen.getByRole("listitem")).toHaveAttribute("data-held")

    // Let go, it still slides to its place.
    fireEvent.pointerUp(window)
    expect(given).toEqual({ drag: "y", layout: true })
    act(() => vi.advanceTimersByTime(300))
    expect(given).toEqual({ drag: false, layout: false })
    expect(screen.getByRole("listitem")).not.toHaveAttribute("data-held")
  })

  it("moves a row with the arrow keys on its handle", () => {
    const handle = show()
    fireEvent.keyDown(handle, { key: "ArrowUp" })
    fireEvent.keyDown(handle, { key: "ArrowDown" })
    fireEvent.keyDown(handle, { key: "a" })
    expect(onMove.mock.calls).toEqual([[-1], [1]])
  })
})
