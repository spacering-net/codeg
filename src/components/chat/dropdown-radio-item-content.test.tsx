import { render, screen } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { DropdownRadioItemContent } from "./dropdown-radio-item-content"

describe("DropdownRadioItemContent", () => {
  it("shows a command's argument hint in the label's line", () => {
    const { container } = render(
      <DropdownRadioItemContent
        label="/mcp"
        hint="[reconnect]"
        description="Show MCP server status."
      />
    )
    expect(screen.getByText("[reconnect]").parentElement).toBe(
      screen.getByText("/mcp").parentElement
    )
    expect((container.firstChild as HTMLElement).title).toBe("/mcp [reconnect]")
  })

  it("keeps the label's line to the label and its badge", () => {
    render(
      <DropdownRadioItemContent
        label="GPT-6.3 Astra"
        recommendedLabel="Recommended"
        aside="Low–Persistent"
        asideTitle="Reasoning effort: Low–Persistent"
        description="Our most capable model."
      />
    )
    const line = screen.getByText("GPT-6.3 Astra").parentElement
    expect(line).toHaveTextContent(/^GPT-6\.3 AstraRecommended$/)
    // A badge without room goes under the name rather than cutting it.
    expect(line).toHaveClass("flex-wrap")
    expect(screen.getByText("Low–Persistent").parentElement).toHaveTextContent(
      "Low–Persistent · Our most capable model."
    )
  })

  it("renders the label alone when the hint is blank", () => {
    const { container } = render(
      <DropdownRadioItemContent label="/compact" hint="  " />
    )
    expect(container.textContent).toBe("/compact")
    expect(container.querySelector("span")).toBeNull()
    expect((container.firstChild as HTMLElement).title).toBe("/compact")
  })
})
