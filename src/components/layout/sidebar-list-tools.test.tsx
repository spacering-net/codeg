import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useState } from "react"
import { describe, expect, it, vi } from "vitest"

import { DropdownMenuItem } from "@/components/ui/dropdown-menu"
import enMessages from "@/i18n/messages/en.json"
import { SidebarListTools } from "./sidebar-list-tools"

/** The tools with their menu state held the way the sidebar holds it. */
function Host({
  allExpanded,
  onLocate,
  onToggleExpandAll,
}: {
  allExpanded: boolean
  onLocate: () => void
  onToggleExpandAll: () => void
}) {
  const [open, setOpen] = useState(false)
  return (
    <SidebarListTools
      onLocate={onLocate}
      allExpanded={allExpanded}
      onToggleExpandAll={onToggleExpandAll}
      viewOptionsOpen={open}
      onViewOptionsOpenChange={setOpen}
      viewOptions={<DropdownMenuItem>Sort rows</DropdownMenuItem>}
    />
  )
}

function renderTools({
  allExpanded = true,
  onLocate = vi.fn(),
  onToggleExpandAll = vi.fn(),
} = {}) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Host
        allExpanded={allExpanded}
        onLocate={onLocate}
        onToggleExpandAll={onToggleExpandAll}
      />
    </NextIntlClientProvider>
  )
}

describe("SidebarListTools", () => {
  it("is the three list tools, in order", () => {
    renderTools()
    expect(
      screen.getAllByRole("button").map((b) => b.getAttribute("aria-label"))
    ).toEqual([
      "Locate Active Conversation",
      "Collapse All Groups",
      "View options",
    ])
  })

  it("runs locate and expand / collapse on click", async () => {
    const onLocate = vi.fn()
    const onToggleExpandAll = vi.fn()
    renderTools({ onLocate, onToggleExpandAll })

    await userEvent.click(
      screen.getByRole("button", { name: "Locate Active Conversation" })
    )
    await userEvent.click(
      screen.getByRole("button", { name: "Collapse All Groups" })
    )
    expect(onLocate).toHaveBeenCalledTimes(1)
    expect(onToggleExpandAll).toHaveBeenCalledTimes(1)
  })

  it("offers to expand once the sections are collapsed", () => {
    renderTools({ allExpanded: false })
    expect(
      screen.getByRole("button", { name: "Expand All Groups" })
    ).toBeTruthy()
    expect(
      screen.queryByRole("button", { name: "Collapse All Groups" })
    ).toBeNull()
  })

  it("opens the view-options menu with the rows it is given", async () => {
    renderTools()
    expect(screen.queryByRole("menuitem", { name: "Sort rows" })).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "View options" }))
    expect(screen.getByRole("menuitem", { name: "Sort rows" })).toBeTruthy()
  })
})
