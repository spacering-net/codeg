import { fireEvent, render, screen } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

import { ItemRow } from "./parts"

function renderRow(onToggle?: () => void, onControl = vi.fn()) {
  render(
    <ItemRow
      icon={<span>icon</span>}
      title="Title"
      line="State line"
      controls={
        <button type="button" onClick={onControl}>
          control
        </button>
      }
      detail={<div>Detail body</div>}
      onToggle={onToggle}
    />
  )
  return onControl
}

describe("ItemRow", () => {
  it("toggles when the row itself is clicked", () => {
    const onToggle = vi.fn()
    renderRow(onToggle)
    fireEvent.click(screen.getByText("Title"))
    fireEvent.click(screen.getByText("State line"))
    fireEvent.click(screen.getByText("icon"))
    expect(onToggle).toHaveBeenCalledTimes(3)
  })

  it("leaves clicks on its controls and its settings alone", () => {
    const onToggle = vi.fn()
    const onControl = renderRow(onToggle)
    fireEvent.click(screen.getByRole("button", { name: "control" }))
    fireEvent.click(screen.getByText("Detail body"))
    expect(onControl).toHaveBeenCalledTimes(1)
    expect(onToggle).not.toHaveBeenCalled()
  })

  it("is not clickable without onToggle", () => {
    renderRow()
    const row = screen.getByText("Title").closest(".px-4")
    expect(row?.className).not.toContain("cursor-pointer")
  })
})
