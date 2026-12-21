import { act, fireEvent, render, screen } from "@testing-library/react"
import { useState } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"

import { MobileActionSheet } from "./mobile-action-sheet"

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

afterEach(() => {
  window.history.replaceState(null, "", "/mobile")
})

describe("MobileActionSheet", () => {
  it("closes on a back, staying on the page", async () => {
    window.history.replaceState(null, "", "/mobile?tab=conversations")
    const onOpenChange = vi.fn()
    const { unmount } = render(
      <MobileActionSheet
        open
        onOpenChange={onOpenChange}
        title="Fix the build"
        actions={[{ key: "open", label: "Open", onSelect: vi.fn() }]}
      />
    )
    await back()
    expect(onOpenChange).toHaveBeenCalledTimes(1)
    expect(onOpenChange).toHaveBeenCalledWith(false)
    expect(window.location.search).toBe("?tab=conversations")
    unmount()
  })

  it("hands its entry to a layer an action opens, so one back closes that", async () => {
    window.history.replaceState(null, "", "/mobile?tab=conversations")
    function SheetThenConfirm() {
      const [sheet, setSheet] = useState(true)
      const [confirm, setConfirm] = useState(false)
      useHistoryBackDismiss(confirm, () => setConfirm(false))
      return (
        <>
          <MobileActionSheet
            open={sheet}
            onOpenChange={setSheet}
            title="Fix the build"
            actions={[
              {
                key: "delete",
                label: "Delete",
                onSelect: () => setConfirm(true),
              },
            ]}
          />
          {confirm ? <p>Really delete?</p> : null}
        </>
      )
    }
    const { unmount } = render(<SheetThenConfirm />)
    const length = window.history.length
    act(() => {
      fireEvent.click(screen.getByText("Delete"))
    })
    expect(screen.getByText("Really delete?")).toBeTruthy()
    // The confirmation took over the sheet's entry rather than pushing one.
    expect(window.history.length).toBe(length)
    await back()
    expect(screen.queryByText("Really delete?")).toBeNull()
    expect(window.location.search).toBe("?tab=conversations")
    unmount()
  })
})
