import { useState } from "react"
import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import enMessages from "@/i18n/messages/en.json"

import { RowMenu } from "./row-menu"

afterEach(cleanup)

/** A button that stays off once pressed, as a [Stop] waiting on its
 *  answer does. */
function Pending({ onPress }: { onPress: () => void }) {
  const [busy, setBusy] = useState(false)
  return (
    <Button
      size="xs"
      variant="outline"
      disabled={busy}
      onClick={() => {
        setBusy(true)
        onPress()
      }}
    >
      Stop
    </Button>
  )
}

function draw(onPress: () => void, onOpen = vi.fn(), onToggle = vi.fn()) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RowMenu
        details={{ open: false, onToggle, label: "Work details" }}
        open={onOpen}
        ends={<Pending onPress={onPress} />}
        dismiss={<Button size="xs">Ignore</Button>}
      />
    </NextIntlClientProvider>
  )
}

const more = () => screen.getByRole("button", { name: "More actions" })

describe("a row's More", () => {
  it("holds the rest of what is done with the row, closes on a press, and keeps a press under way off when opened again", () => {
    const press = vi.fn()
    const open = vi.fn()
    const toggle = vi.fn()
    draw(press, open, toggle)
    // Closed: none of its lines on the page.
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    fireEvent.click(more())
    expect(screen.getByRole("button", { name: "Open" })).toBeTruthy()
    // In its parts, in order — its details, where it leads, what ends it,
    // [Ignore] — one that holds nothing left out (no hairline for it).
    const parts = [
      ...document.querySelectorAll<HTMLElement>(
        "[data-pa-row-menu-items] [data-pa-menu-part]"
      ),
    ]
    expect(parts.map((p) => p.dataset.paMenuPart)).toEqual([
      "details",
      "views",
      "ends",
      "dismiss",
    ])
    expect(parts.map((p) => p.textContent)).toEqual([
      "Work details",
      "Open",
      "Stop",
      "Ignore",
    ])
    expect(parts[0].className).toContain("empty:hidden")
    // Its details' line: shown or not, pressed it says so — and closes.
    const details = screen.getByRole("button", { name: "Work details" })
    expect(details.getAttribute("aria-pressed")).toBe("false")
    fireEvent.click(details)
    expect(toggle).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    fireEvent.click(more())
    expect(screen.getByRole("button", { name: "Ignore" })).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Stop" }))
    expect(press).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    // Opened again: still off — not a second press.
    fireEvent.click(more())
    const stop = screen.getByRole("button", { name: "Stop" })
    expect(stop).toBeDisabled()
    fireEvent.click(stop)
    expect(press).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole("button", { name: "Open" }))
    expect(open).toHaveBeenCalledTimes(1)
  })

  it("stays open while a menu of one of its lines is, and closes once a line of that menu is picked", () => {
    const picked = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <RowMenu
          views={
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="xs" variant="outline">
                  Put off
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent>
                <DropdownMenuItem onSelect={picked}>An hour</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          }
        />
      </NextIntlClientProvider>
    )
    fireEvent.click(more())
    const putOff = screen.getByRole("button", { name: "Put off" })
    fireEvent.keyDown(putOff, { key: "Enter" })
    const hour = screen.getByRole("menuitem", { name: "An hour" })
    // Into its menu: still open (hidden from the accessibility tree
    // under that menu, as all else is).
    fireEvent.focus(hour)
    fireEvent.pointerDown(hour)
    const bubble = () => document.querySelector("[data-pa-row-menu-items]")
    expect(bubble()?.textContent).toContain("Put off")
    fireEvent.click(hour)
    expect(picked).toHaveBeenCalledTimes(1)
    expect(bubble()).toBeNull()
  })
})
