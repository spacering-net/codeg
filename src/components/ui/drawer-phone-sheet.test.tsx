import { act, render, screen, waitFor } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

function popup() {
  return document.querySelector<HTMLElement>("[data-slot=drawer-popup]")
}

function sheet(swipeDirection: "down" | "right") {
  return (
    <Drawer open swipeDirection={swipeDirection}>
      <DrawerContent className="w-[calc(100%-1rem)] p-0">
        <DrawerTitle>Panel</DrawerTitle>
        <div>body</div>
      </DrawerContent>
    </Drawer>
  )
}

describe("drawer on the phone", () => {
  it("shows a side drawer as a tall modal sheet dragged by its grabber", async () => {
    render(<MobileUiProvider>{sheet("right")}</MobileUiProvider>)
    await settle()

    const el = popup()!
    expect(el.getAttribute("data-swipe-axis")).toBe("y")
    // As wide as the page: beside a status bar at the side, not under it.
    expect(el.classList).toContain("w-auto")
    expect(el.className).toContain("left-[var(--safe-left,0px)]")
    expect(el.className).toContain("right-[var(--safe-right,0px)]")
    expect(el.className).not.toContain("w-[calc(100%-1rem)]")
    expect(el.className).toContain("rounded-t-2xl")
    expect(el.className).toContain(
      "h-[calc(100dvh-var(--safe-top,0px)-0.5rem)]"
    )
    expect(el.querySelector("[data-slot=drawer-swipe-handle]")).not.toBeNull()
    // The panel's own touches stay its own: only the grabber drags.
    expect(
      el
        .querySelector("[data-slot=drawer-content]")
        ?.hasAttribute("data-base-ui-swipe-ignore")
    ).toBe(true)
    // Over a dimmed page.
    expect(document.querySelector("[data-slot=drawer-overlay]")).not.toBeNull()
  })

  it("keeps a bottom sheet swipeable anywhere and sized to its content", async () => {
    render(<MobileUiProvider>{sheet("down")}</MobileUiProvider>)
    await settle()

    const el = popup()!
    expect(el.className).not.toContain("h-[calc(100dvh")
    expect(
      el
        .querySelector("[data-slot=drawer-content]")
        ?.hasAttribute("data-base-ui-swipe-ignore")
    ).toBe(false)
    expect(el.querySelector("[data-slot=drawer-swipe-handle]")).not.toBeNull()
    // A drag that starts on an icon scrolls the list the icon is in.
    expect(el.querySelector("[data-slot=drawer-content]")?.className).toContain(
      "[&_svg]:pointer-events-none"
    )
  })

  it("gives the focus back to what had it, and to nothing else", async () => {
    const page = (open: boolean) => (
      <MobileUiProvider>
        {/* A tap on a button gives it no focus on iOS, but what is around it
            that takes one. */}
        <div data-testid="around" tabIndex={-1}>
          <input aria-label="composer" />
        </div>
        <Drawer open={open} swipeDirection="down">
          <DrawerContent>
            <DrawerTitle>Panel</DrawerTitle>
            <button type="button">pick</button>
          </DrawerContent>
        </Drawer>
      </MobileUiProvider>
    )
    const composer = () => screen.getByLabelText("composer")
    const openAndClose = async () => {
      rerender(page(true))
      await waitFor(() =>
        expect(popup()?.contains(document.activeElement)).toBe(true)
      )
      rerender(page(false))
      await waitFor(() => expect(popup()).toBeNull())
      await settle()
    }
    const { rerender } = render(page(false))

    composer().focus()
    await openAndClose()
    expect(composer()).toHaveFocus()

    // Not the first thing in there that takes it, nor what the sheet before
    // was opened over: the keyboard would come up.
    screen.getByTestId("around").focus()
    await openAndClose()
    expect(composer()).not.toHaveFocus()

    composer().blur()
    await openAndClose()
    expect(composer()).not.toHaveFocus()
  })

  it("leaves the desktop's drawers as they are", async () => {
    render(sheet("right"))
    await settle()

    const el = popup()!
    expect(el.getAttribute("data-swipe-axis")).toBe("x")
    expect(el.className).toContain("w-[calc(100%-1rem)]")
    expect(el.querySelector("[data-slot=drawer-swipe-handle]")).toBeNull()
    expect(document.querySelector("[data-slot=drawer-overlay]")).toBeNull()
  })
})
