import { render } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"

function renderGap(props: { belowChrome?: boolean; collapsed?: boolean }) {
  const { container } = render(
    <ResizablePanelGroup direction="horizontal">
      <ResizablePanel defaultSize={50} />
      <ResizableHandle variant="gap" {...props} />
      <ResizablePanel defaultSize={50} />
    </ResizablePanelGroup>
  )
  return container.querySelector<HTMLElement>("[data-panel-resize-handle-id]")!
}

describe("ResizableHandle gap below the window chrome", () => {
  it("starts the handle below the chrome row and leaves that row to the window", () => {
    const handle = renderGap({ belowChrome: true })
    expect(handle.className).toContain("mt-[calc(2.5rem+5px)]")
    const drag = handle.querySelector("[data-tauri-drag-region]")
    expect(drag).not.toBeNull()
    expect(drag?.className).toContain("bottom-full")
  })

  it("keeps a plain gap full height, with no drag region", () => {
    const handle = renderGap({})
    expect(handle.className).not.toContain("mt-[")
    expect(handle.querySelector("[data-tauri-drag-region]")).toBeNull()
  })
})
