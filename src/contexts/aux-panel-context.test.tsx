import { act, render } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  AuxPanelProvider,
  useAuxPanelContext,
  useOptionalAuxPanelTabs,
  type AuxPanelTabsValue,
} from "./aux-panel-context"

vi.mock("@/lib/platform", () => ({ isDesktop: () => false }))
vi.mock("@/hooks/use-platform", () => ({ detectPlatform: () => "macos" }))
vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolderId: null }),
}))

/** Reports each render's full context value. */
function FullProbe({
  onRender,
}: {
  onRender: (value: ReturnType<typeof useAuxPanelContext>) => void
}) {
  onRender(useAuxPanelContext())
  return null
}

/** Reports each render's width-free context value. */
function TabsProbe({
  onRender,
}: {
  onRender: (value: AuxPanelTabsValue | null) => void
}) {
  onRender(useOptionalAuxPanelTabs())
  return null
}

describe("the aux panel's width-free context", () => {
  beforeEach(() => {
    localStorage.clear()
  })

  it("does not change while the panel is resized, only when its tab or open state does", () => {
    const full: { value: ReturnType<typeof useAuxPanelContext> | null } = {
      value: null,
    }
    const tabs: { value: AuxPanelTabsValue | null } = { value: null }
    let renders = 0
    const onFull = (value: ReturnType<typeof useAuxPanelContext>) => {
      full.value = value
    }
    const onTabs = (value: AuxPanelTabsValue | null) => {
      renders += 1
      tabs.value = value
    }
    render(
      <AuxPanelProvider>
        <FullProbe onRender={onFull} />
        <TabsProbe onRender={onTabs} />
      </AuxPanelProvider>
    )
    const before = renders

    // Every drag step sets the width: the width-free consumer stays put.
    act(() => full.value?.setWidth(400))
    act(() => full.value?.setWidth(500))
    expect(full.value?.width).toBe(500)
    expect(renders).toBe(before)

    // Opening a tab is what it is for.
    act(() => tabs.value?.openTab("file_tree"))
    expect(tabs.value?.isOpen).toBe(true)
    expect(tabs.value?.activeTab).toBe("file_tree")
    expect(renders).toBe(before + 1)
  })
})
