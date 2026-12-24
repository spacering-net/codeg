import { act, fireEvent, render, screen } from "@testing-library/react"
import { useState } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "./context-menu"
import { ImagePreviewDialog } from "./image-preview-dialog"

const onDownload = vi.fn()

/** jsdom has none, and drops what sets a pointer event apart. */
class TestPointerEvent extends MouseEvent {
  pointerId: number
  pointerType: string
  isPrimary: boolean
  constructor(type: string, init: PointerEventInit = {}) {
    super(type, init)
    this.pointerId = init.pointerId ?? 1
    this.pointerType = init.pointerType ?? "touch"
    this.isPrimary = init.isPrimary ?? true
  }
}

function tapPicture() {
  fireEvent.pointerDown(picture())
  fireEvent.pointerUp(picture())
  fireEvent.click(picture())
}

function Preview() {
  const [open, setOpen] = useState(true)
  return (
    <ImagePreviewDialog
      src="data:image/png;base64,QQ=="
      alt="Shot"
      open={open}
      onOpenChange={setOpen}
      onDownload={onDownload}
      renderImage={(image) => (
        <ContextMenu>
          <ContextMenuTrigger asChild>
            <div>{image}</div>
          </ContextMenuTrigger>
          <ContextMenuContent>
            <ContextMenuItem>Copy</ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
      )}
    />
  )
}

function renderPhone() {
  return render(
    <MobileUiProvider>
      <Preview />
    </MobileUiProvider>
  )
}

// Hidden from the roles while the menu is open over it.
const picture = () => screen.getByAltText("Shot")

describe("ImagePreviewDialog", () => {
  beforeEach(() => {
    onDownload.mockClear()
    window.history.replaceState(null, "")
    vi.useFakeTimers()
    vi.stubGlobal("PointerEvent", TestPointerEvent)
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it("closes on a tap on the picture in the phone UI", () => {
    renderPhone()
    fireEvent.click(picture())
    act(() => void vi.runAllTimers())
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("zooms on a double tap and back on another, staying open", () => {
    renderPhone()
    for (const zoomed of [true, false]) {
      tapPicture()
      tapPicture()
      act(() => void vi.runAllTimers())
      expect(screen.getByRole("dialog")).toBeInTheDocument()
      expect(picture().style.transform).toContain(
        zoomed ? "scale(2.5)" : "scale(1)"
      )
    }
  })

  it("opens whole again after it was closed zoomed", () => {
    const at = (open: boolean) => (
      <ImagePreviewDialog
        src="data:image/png;base64,QQ=="
        alt="Shot"
        open={open}
        onOpenChange={() => {}}
      />
    )
    const { rerender } = render(at(true))
    tapPicture()
    tapPicture()
    expect(picture().style.transform).toContain("scale(2.5)")
    rerender(at(false))
    rerender(at(true))
    expect(picture().style.transform).toBe("")
  })

  it("opens over its backdrop when the picture comes with the opening", () => {
    // As the callers that hold no picture while closed do.
    const at = (src: string) => (
      <ImagePreviewDialog
        src={src}
        alt="Shot"
        open={src !== ""}
        onOpenChange={() => {}}
      />
    )
    const { rerender } = render(at(""))
    // Both are `z-50`, so the later of the two is the one on top.
    const expectOnTop = () =>
      expect(
        document
          .querySelector(".fixed.inset-0.bg-black\\/80")!
          .compareDocumentPosition(screen.getByRole("dialog"))
      ).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    rerender(at("data:image/png;base64,QQ=="))
    expectOnTop()
    // Another picture in its place opens whole, and on top too.
    tapPicture()
    tapPicture()
    expect(picture().style.transform).toContain("scale(2.5)")
    rerender(at("data:image/png;base64,Qg=="))
    expect(picture().style.transform).toBe("")
    expectOnTop()
    rerender(at(""))
    expect(screen.queryByRole("dialog")).toBeNull()
    rerender(at("data:image/png;base64,QQ=="))
    expectOnTop()
  })

  it("zooms with two fingers, and stays open on the click after it", () => {
    renderPhone()
    const at = (pointerId: number, clientX: number) => ({
      pointerId,
      clientX,
      clientY: 0,
      pointerType: "touch",
      isPrimary: pointerId === 1,
    })
    fireEvent.pointerDown(picture(), at(1, 0))
    fireEvent.pointerDown(picture(), at(2, 100))
    fireEvent.pointerMove(picture(), at(2, 200))
    expect(picture().style.transform).toContain("scale(2)")
    fireEvent.pointerMove(picture(), at(2, 150))
    expect(picture().style.transform).toContain("scale(1.5)")
    fireEvent.pointerUp(picture(), at(2, 150))
    fireEvent.pointerUp(picture(), at(1, 0))
    fireEvent.click(picture())
    act(() => void vi.runAllTimers())
    expect(screen.getByRole("dialog")).toBeInTheDocument()
  })

  it("stays open on a click on the picture elsewhere", () => {
    render(<Preview />)
    fireEvent.click(picture())
    expect(screen.getByRole("dialog")).toBeInTheDocument()
    fireEvent.click(screen.getByRole("dialog"))
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("closes with its button, and stays open on a download", () => {
    renderPhone()
    fireEvent.click(screen.getByRole("button", { name: "Download" }))
    expect(onDownload).toHaveBeenCalledOnce()
    expect(screen.getByRole("dialog")).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Close" }))
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("stays open on the clicks that open and put away the picture's menu", () => {
    renderPhone()
    const overlay = document.querySelector(".fixed.inset-0.bg-black\\/80")!
    fireEvent.contextMenu(picture())
    expect(screen.getByRole("menu")).toBeInTheDocument()
    // The long press let go.
    fireEvent.click(picture())
    act(() => void vi.runAllTimers())
    expect(picture()).toBeInTheDocument()
    // A tap beside the menu: pressed with it open, clicked with it gone.
    fireEvent.pointerDown(overlay)
    expect(screen.queryByRole("menu")).toBeNull()
    fireEvent.click(picture())
    act(() => void vi.runAllTimers())
    expect(screen.getByRole("dialog")).toBeInTheDocument()
    // The next tap is the preview's again.
    fireEvent.pointerDown(picture())
    fireEvent.click(picture())
    act(() => void vi.runAllTimers())
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("closes on a back", () => {
    renderPhone()
    // The entry the preview was opened from, as a back lands on it.
    act(() => {
      window.history.replaceState(null, "")
      window.dispatchEvent(new PopStateEvent("popstate"))
    })
    expect(screen.queryByRole("dialog")).toBeNull()
  })
})
