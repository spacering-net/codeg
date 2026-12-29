import { render, screen } from "@testing-library/react"
import { useRef } from "react"
import { afterEach, describe, expect, it } from "vitest"

import { useReleaseEditing } from "./use-release-editing"

function Screen({ hidden }: { hidden: boolean }) {
  const ref = useRef<HTMLDivElement | null>(null)
  useReleaseEditing(ref, hidden)
  return (
    <div ref={ref} style={{ visibility: hidden ? "hidden" : "visible" }}>
      <div data-testid="editor" tabIndex={0}>
        typed
      </div>
    </div>
  )
}

function Screens({ hidden }: { hidden: boolean }) {
  return (
    <>
      <Screen hidden={hidden} />
      <p data-testid="beside">beside it</p>
    </>
  )
}

const caretIn = (id: string) =>
  document.getSelection()?.collapse(screen.getByTestId(id).firstChild, 1)

afterEach(() => document.getSelection()?.removeAllRanges())

describe("useReleaseEditing", () => {
  it("lets go of the focus and of the caret as it is hidden", () => {
    const { rerender } = render(<Screens hidden={false} />)
    screen.getByTestId("editor").focus()
    caretIn("editor")

    rerender(<Screens hidden />)

    expect(document.body).toHaveFocus()
    expect(document.getSelection()?.rangeCount).toBe(0)
  })

  it("lets go of a caret the focus has left already", () => {
    const { rerender } = render(<Screens hidden={false} />)
    caretIn("editor")

    rerender(<Screens hidden />)

    expect(document.getSelection()?.rangeCount).toBe(0)
  })

  it("leaves what is selected beside it, and what is on screen", () => {
    const { rerender } = render(<Screens hidden={false} />)
    caretIn("beside")
    rerender(<Screens hidden />)
    expect(document.getSelection()?.rangeCount).toBe(1)

    screen.getByTestId("editor").focus()
    caretIn("editor")
    rerender(<Screens hidden={false} />)
    expect(screen.getByTestId("editor")).toHaveFocus()
    expect(document.getSelection()?.rangeCount).toBe(1)
  })
})
