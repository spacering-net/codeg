import { act, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useState } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"

import { PhoneSheet } from "./phone-sheet"

/** A browser back; bounded, as with no entry of the sheet's own it would
 *  have nowhere to go and no `popstate` would come. */
async function back() {
  await act(async () => {
    await new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, 500)
      window.addEventListener(
        "popstate",
        () => {
          clearTimeout(timer)
          resolve()
        },
        { once: true }
      )
      window.history.back()
    })
  })
}

const behind = vi.fn()

function Harness() {
  const [open, setOpen] = useState(false)
  const [detail, setDetail] = useState(false)
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <div onClick={behind} onPointerDown={behind} onContextMenu={behind}>
          <PhoneSheet
            open={open}
            onOpenChange={setOpen}
            title="Branches"
            trigger={<button type="button">main</button>}
            page={
              detail
                ? {
                    title: "feature/a",
                    onBack: () => setDetail(false),
                    children: <button type="button">Merge</button>,
                  }
                : null
            }
          >
            <input aria-label="Search" />
            <button type="button" onClick={() => setDetail(true)}>
              feature/a
            </button>
          </PhoneSheet>
        </div>
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
}

const row = () => screen.getByText("feature/a", { selector: "button" })
const merge = () => screen.queryByRole("button", { name: "Merge" })

async function openSheet() {
  const user = userEvent.setup()
  render(<Harness />)
  await user.click(screen.getByRole("button", { name: "main" }))
  await screen.findByRole("dialog", { name: "Branches" })
  return user
}

afterEach(() => {
  behind.mockClear()
  window.history.replaceState(null, "", "/mobile")
})

describe("PhoneSheet", () => {
  it("opens without taking the focus into its search box", async () => {
    await openSheet()
    expect(screen.getByLabelText("Search")).not.toHaveFocus()
    expect(document.activeElement).toBe(screen.getByRole("dialog"))
  })

  it("shows a second level over the first, which waits as it was", async () => {
    const user = await openSheet()
    await user.type(screen.getByLabelText("Search"), "fea")
    await user.click(row())
    expect(merge()).toBeInTheDocument()
    expect(row().closest("[inert]")).not.toBeNull()
    expect(screen.getByRole("group", { name: "feature/a" })).toHaveFocus()

    await user.click(screen.getByRole("button", { name: "Back" }))
    expect(merge()).toBeNull()
    expect(screen.getByLabelText("Search")).toHaveValue("fea")
    expect(row()).toHaveFocus()
  })

  it("goes up one level on a system back, then closes", async () => {
    const user = await openSheet()
    await user.click(row())
    await back()
    expect(merge()).toBeNull()
    expect(screen.getByRole("dialog")).toBeInTheDocument()
    await back()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("goes up one level on Escape, then closes", async () => {
    const user = await openSheet()
    await user.click(row())
    await user.keyboard("{Escape}")
    expect(merge()).toBeNull()
    expect(screen.getByRole("dialog")).toBeInTheDocument()
    await user.keyboard("{Escape}")
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("keeps what happens in it from what it is rendered in", async () => {
    const user = await openSheet()
    behind.mockClear()
    await user.click(screen.getByText("Branches"))
    await user.pointer({
      keys: "[MouseRight]",
      target: row(),
    })
    expect(behind).not.toHaveBeenCalled()
  })
})
