import { render, screen } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"
import { useAuxTabActive, useAuxTabShown } from "@/hooks/use-aux-tab-active"

// The hook only asks two contexts two questions, so the fakes answer exactly
// that and nothing else. `panel` is `null` for a tab body rendered on its own.
const scene: {
  panel: { isOpen: boolean; activeTab: string } | null
  route: { isConversations: boolean } | null
} = {
  panel: null,
  route: null,
}

vi.mock("@/contexts/aux-panel-context", () => ({
  useOptionalAuxPanelTabs: () => scene.panel,
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => scene.route,
}))

function Probe({ tab = "tasks" as const }: { tab?: "tasks" }) {
  return <span data-testid="probe">{String(useAuxTabActive(tab))}</span>
}

function probe(): string {
  render(<Probe />)
  return screen.getByTestId("probe").textContent ?? ""
}

describe("useAuxTabActive", () => {
  it("counts a tab body with no panel above it as on screen", () => {
    scene.panel = null
    scene.route = null
    expect(probe()).toBe("true")
  })

  it("is off screen while the panel is closed, even on that tab", () => {
    scene.panel = { isOpen: false, activeTab: "tasks" }
    scene.route = { isConversations: true }
    expect(probe()).toBe("false")
  })

  it("is off screen while another tab is selected", () => {
    scene.panel = { isOpen: true, activeTab: "automations" }
    scene.route = { isConversations: true }
    expect(probe()).toBe("false")
  })

  it("is on screen when the panel is open on it and the workspace is showing", () => {
    scene.panel = { isOpen: true, activeTab: "tasks" }
    scene.route = { isConversations: true }
    expect(probe()).toBe("true")
  })

  it("is off screen while a workbench route covers the workspace", () => {
    scene.panel = { isOpen: true, activeTab: "tasks" }
    scene.route = { isConversations: false }
    expect(probe()).toBe("false")
  })

  it("treats a missing route context as the ordinary conversation view", () => {
    scene.panel = { isOpen: true, activeTab: "tasks" }
    scene.route = null
    expect(probe()).toBe("true")
  })
})

describe("useAuxTabShown", () => {
  function Shown({ onShown }: { onShown: () => void }) {
    useAuxTabShown("tasks", onShown)
    return null
  }

  it("fires on mount when already showing, and on each return to screen", () => {
    scene.route = { isConversations: true }
    scene.panel = { isOpen: true, activeTab: "tasks" }
    const first = vi.fn()
    const { rerender } = render(<Shown onShown={first} />)
    expect(first).toHaveBeenCalledTimes(1)

    // Re-renders while showing don't fire again.
    rerender(<Shown onShown={first} />)
    expect(first).toHaveBeenCalledTimes(1)

    // Another tab picked: nothing fires.
    scene.panel = { isOpen: true, activeTab: "automations" }
    rerender(<Shown onShown={first} />)
    expect(first).toHaveBeenCalledTimes(1)

    // Back on screen: the LATEST callback fires.
    const latest = vi.fn()
    scene.panel = { isOpen: true, activeTab: "tasks" }
    rerender(<Shown onShown={latest} />)
    expect(first).toHaveBeenCalledTimes(1)
    expect(latest).toHaveBeenCalledTimes(1)

    // A workbench route covering the workspace and handing it back counts too.
    scene.route = { isConversations: false }
    rerender(<Shown onShown={latest} />)
    scene.route = { isConversations: true }
    rerender(<Shown onShown={latest} />)
    expect(latest).toHaveBeenCalledTimes(2)
  })

  it("does not fire on a mount behind another tab", () => {
    scene.route = { isConversations: true }
    scene.panel = { isOpen: true, activeTab: "automations" }
    const onShown = vi.fn()
    render(<Shown onShown={onShown} />)
    expect(onShown).not.toHaveBeenCalled()
  })
})
