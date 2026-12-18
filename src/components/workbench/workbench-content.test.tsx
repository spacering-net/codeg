import { fireEvent, render, screen } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

// The registry is what is under test, not the pages it points at — each is
// replaced by a marker, which also keeps their data layers out of the test.
vi.mock("@/components/automations/automations-page", () => ({
  AutomationsPage: () => <div>PAGE automations</div>,
  AutomationsPageTitle: () => <div>TITLE automations</div>,
}))
vi.mock("@/components/tasks/tasks-page", () => ({
  TasksPage: () => <div>PAGE tasks</div>,
  TasksPageTitle: () => <div>TITLE tasks</div>,
}))
vi.mock("@/components/tasks/tasks-chrome-actions", () => ({
  TasksChromeActions: () => <div>ACTIONS tasks</div>,
}))
vi.mock("@/components/forge/forge-page", () => ({
  ForgePage: () => <div>PAGE forge</div>,
  ForgePageTitle: () => <div>TITLE forge</div>,
}))
vi.mock("@/components/forge/forge-chrome-actions", () => ({
  ForgeChromeActions: () => <div>ACTIONS forge</div>,
}))
vi.mock("@/components/token-usage/token-usage-page", () => ({
  TokenUsagePage: () => <div>PAGE tokenUsage</div>,
  TokenUsagePageTitle: () => <div>TITLE tokenUsage</div>,
}))
vi.mock("@/components/token-usage/token-usage-chrome-actions", () => ({
  TokenUsageChromeActions: () => <div>ACTIONS tokenUsage</div>,
}))
vi.mock("@/components/usage-limits/usage-limits-page", () => ({
  UsageLimitsPage: () => <div>PAGE usageLimits</div>,
  UsageLimitsPageTitle: () => <div>TITLE usageLimits</div>,
  UsageLimitsChromeActions: () => <div>ACTIONS usageLimits</div>,
}))
vi.mock("@/components/canvas/canvas-page", () => ({
  CanvasPage: () => <div>PAGE canvas</div>,
  CanvasPageTitle: () => <div>TITLE canvas</div>,
}))
vi.mock("@/components/personal-agent/personal-agent-page", () => ({
  PersonalAgentPage: () => <div>PAGE personalAgent</div>,
  PersonalAgentPageTitle: () => <div>TITLE personalAgent</div>,
  PersonalAgentTitleTrail: () => <div>TRAIL personalAgent</div>,
  PersonalAgentChromeActions: () => <div>ACTIONS personalAgent</div>,
}))
vi.mock("@/components/harness/harness-chrome-actions", () => ({
  HarnessChromeActions: () => <div>ACTIONS harness</div>,
}))
vi.mock("@/components/extensions/extension-page", () => ({
  ExtensionPage: () => <div>PAGE extension</div>,
  ExtensionPageTitle: () => <div>TITLE extension</div>,
}))
vi.mock("@/components/extensions/page-actions", () => ({
  ExtensionChromeActions: () => <div>ACTIONS extension</div>,
}))
vi.mock("@/components/harness/harness-page", () => ({
  HarnessPage: () => <div>PAGE harness</div>,
  HarnessPageTitle: () => <div>TITLE harness</div>,
}))

import {
  WorkbenchRouteProvider,
  useWorkbenchRoute,
  type WorkbenchRouteId,
} from "@/contexts/workbench-route-context"
import { SIDEBAR_NAV_ITEM_IDS } from "@/lib/sidebar-view-mode-storage"
import {
  WorkbenchRouteChromeActions,
  WorkbenchRoutePage,
  WorkbenchRouteStrip,
  WorkbenchRouteTrail,
  useHasWorkbenchRouteStrip,
} from "./workbench-content"

const FULL_PAGE_ROUTES: WorkbenchRouteId[] = [
  "personalAgent",
  "automations",
  "tasks",
  "forge",
  "tokenUsage",
  "usageLimits",
  "canvas",
  "harness",
]

function Go({ to }: { to: WorkbenchRouteId }) {
  const { setRoute } = useWorkbenchRoute()
  return (
    <button type="button" onClick={() => setRoute(to)}>
      go {to}
    </button>
  )
}

function HasStrip() {
  return (
    <span data-testid="has-strip">{String(useHasWorkbenchRouteStrip())}</span>
  )
}

function renderWorkbench(routes: WorkbenchRouteId[]) {
  return render(
    <WorkbenchRouteProvider>
      {routes.map((route) => (
        <Go key={route} to={route} />
      ))}
      <HasStrip />
      <div data-testid="strip">
        <WorkbenchRouteStrip />
      </div>
      <div data-testid="actions">
        <WorkbenchRouteChromeActions buttonClassName="" iconClassName="" />
      </div>
      <div data-testid="page">
        <WorkbenchRoutePage />
      </div>
      <div data-testid="trail">
        <WorkbenchRouteTrail />
      </div>
    </WorkbenchRouteProvider>
  )
}

describe("workbench route registry", () => {
  it("renders nothing over the conversation workspace", () => {
    renderWorkbench([])

    expect(screen.getByTestId("page").textContent).toBe("")
    expect(screen.getByTestId("strip").textContent).toBe("")
    expect(screen.getByTestId("has-strip").textContent).toBe("false")
  })

  it.each(FULL_PAGE_ROUTES)(
    "gives the %s route its page and its title strip",
    (route) => {
      renderWorkbench([route])
      fireEvent.click(screen.getByText(`go ${route}`))

      expect(screen.getByTestId("page").textContent).toBe(`PAGE ${route}`)
      expect(screen.getByTestId("strip").textContent).toBe(`TITLE ${route}`)
      // The layout draws the strip's bottom border from this answer.
      expect(screen.getByTestId("has-strip").textContent).toBe("true")
    }
  )

  it("swaps the page when the route changes, and clears it on the way back", () => {
    renderWorkbench(["harness", "tasks", "conversations"])

    fireEvent.click(screen.getByText("go harness"))
    expect(screen.getByTestId("page").textContent).toBe("PAGE harness")

    fireEvent.click(screen.getByText("go tasks"))
    expect(screen.getByTestId("page").textContent).toBe("PAGE tasks")

    fireEvent.click(screen.getByText("go conversations"))
    expect(screen.getByTestId("page").textContent).toBe("")
  })

  it("puts Harness's refresh in the window chrome, as Tasks puts its own", () => {
    renderWorkbench([
      "harness",
      "tasks",
      "tokenUsage",
      "usageLimits",
      "canvas",
      "extension",
    ])

    fireEvent.click(screen.getByText("go harness"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS harness")

    // Token usage keeps a way to the limits page that switches cannot hide.
    fireEvent.click(screen.getByText("go tokenUsage"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS tokenUsage")
    // …and the limits page one back to the dashboard.
    fireEvent.click(screen.getByText("go usageLimits"))
    expect(screen.getByTestId("actions").textContent).toBe(
      "ACTIONS usageLimits"
    )

    fireEvent.click(screen.getByText("go tasks"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS tasks")

    // An extension page: the page's own header actions (API 1.3).
    fireEvent.click(screen.getByText("go extension"))
    expect(screen.getByTestId("actions").textContent).toBe("ACTIONS extension")

    // Control: a route with nothing of its own leaves the slot empty.
    fireEvent.click(screen.getByText("go canvas"))
    expect(screen.getByTestId("actions").textContent).toBe("")
  })

  it("gives the flexible strip slot a drag region on a route with no trail", () => {
    // The layout puts exactly one flexible element in the strip row: the
    // trail. A route with no tabs of its own must still fill it, or the row
    // loses its window-drag region and the width beside the title.
    renderWorkbench(["canvas", "personalAgent"])

    fireEvent.click(screen.getByText("go canvas"))
    expect(
      screen.getByTestId("trail").querySelector("[data-tauri-drag-region]")
    ).not.toBeNull()
    expect(screen.getByTestId("trail").textContent).toBe("")

    fireEvent.click(screen.getByText("go personalAgent"))
    expect(screen.getByTestId("trail").textContent).toBe("TRAIL personalAgent")
    expect(
      screen.getByTestId("trail").querySelector("[data-tauri-drag-region]")
    ).toBeNull()
  })

  it("has a page behind every row the sidebar can show", () => {
    // The sidebar builds its rows from this list and calls `setRoute(id)` for
    // each: an id with no page would be a row that opens a blank screen.
    renderWorkbench([...SIDEBAR_NAV_ITEM_IDS])

    for (const id of SIDEBAR_NAV_ITEM_IDS) {
      fireEvent.click(screen.getByText(`go ${id}`))
      expect(screen.getByTestId("page").textContent).toBe(`PAGE ${id}`)
      expect(screen.getByTestId("strip").textContent).toBe(`TITLE ${id}`)
    }
  })
})
