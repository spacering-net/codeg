import { act, render } from "@testing-library/react"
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
