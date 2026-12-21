import { render, screen } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { IslandHeader } from "./island"

describe("IslandHeader", () => {
  it("never shortens the title; the count drops out when the header is narrow", () => {
    render(
      <IslandHeader
        title="Pull requests"
        count={<span>209</span>}
        context={<span>owner/repo</span>}
      />
    )
    const title = screen.getByRole("heading", { level: 2 })
    expect(title.className).toContain("shrink-0")
    expect(title.className).not.toContain("truncate")

    const header = title.parentElement!
    expect(header.className).toContain("@container/island-header")
    const count = screen.getByText("209").parentElement!
    expect(count.className).toContain("@max-[20rem]/island-header:hidden")
    // The context is what gives way first.
    const context = screen.getByText("owner/repo").parentElement!
    expect(context.className).toContain("truncate")
  })
})
