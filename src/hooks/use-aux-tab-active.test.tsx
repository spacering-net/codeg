import { render, screen } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"
import { useAuxTabActive } from "@/hooks/use-aux-tab-active"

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
  useOptionalAuxPanelContext: () => scene.panel,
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
