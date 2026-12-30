import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it } from "vitest"

import { AgentPlanOverlay } from "./agent-plan-overlay"
import enMessages from "@/i18n/messages/en.json"
import type { PlanEntryInfo } from "@/lib/types"

function renderWithIntl(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

const sampleEntries: PlanEntryInfo[] = [
  { content: "First step", priority: "high", status: "completed" },
  { content: "Second step", priority: "medium", status: "in_progress" },
  { content: "Third step", priority: "low", status: "pending" },
]

const liveEntries: PlanEntryInfo[] = [
  { content: "Build step", priority: "high", status: "in_progress" },
]

describe("AgentPlanOverlay", () => {
  it("renders nothing when entries are empty", () => {
    const { container } = renderWithIntl(
      <AgentPlanOverlay entries={[]} planKey="p-empty" />
    )
    expect(container.firstChild).toBeNull()
  })

  it("renders nothing when visible=false even with entries", () => {
    const { container } = renderWithIntl(
      <AgentPlanOverlay entries={sampleEntries} planKey="p-1" visible={false} />
    )
    expect(container.firstChild).toBeNull()
  })

  it("renders title and completed/total badge when expanded", () => {
    renderWithIntl(
      <AgentPlanOverlay
        entries={sampleEntries}
        planKey="p-1"
        defaultExpanded={true}
      />
    )
    expect(screen.getByText("Agent Plan")).toBeInTheDocument()
    expect(screen.getByText("1/3")).toBeInTheDocument()
    expect(screen.getByText("First step")).toBeInTheDocument()
    expect(screen.getByText("Second step")).toBeInTheDocument()
    expect(screen.getByText("Third step")).toBeInTheDocument()
  })

  it("shows the running reply's plan over the settled one", () => {
    renderWithIntl(
      <AgentPlanOverlay
        liveEntries={liveEntries}
        entries={sampleEntries}
        planKey="p-live"
        defaultExpanded
      />
    )
    expect(screen.getByText("Build step")).toBeInTheDocument()
    expect(screen.queryByText("First step")).not.toBeInTheDocument()
    expect(screen.getByText("0/1")).toBeInTheDocument()
  })

  it("when all entries are completed, defaults to the collapsed summary", () => {
    // defaultExpanded && hasIncompleteEntries → resolvedDefaultExpanded.
    // With every status=completed, the overlay starts collapsed even when
    // defaultExpanded=true so the user isn't pestered after the agent is done.
    const allDone: PlanEntryInfo[] = [
      { content: "Done A", priority: "high", status: "completed" },
      { content: "Done B", priority: "low", status: "completed" },
    ]
    renderWithIntl(
      <AgentPlanOverlay
        entries={allDone}
        planKey="p-done"
        defaultExpanded={true}
      />
    )
    // Collapsed pill renders "Plan 2/2", not the full task list.
    expect(screen.getByText("Plan 2/2")).toBeInTheDocument()
    expect(screen.queryByText("Done A")).not.toBeInTheDocument()
  })

  it("clicking the collapsed pill expands the overlay", () => {
    const allDone: PlanEntryInfo[] = [
      { content: "Done A", priority: "high", status: "completed" },
    ]
    renderWithIntl(
      <AgentPlanOverlay
        entries={allDone}
        planKey="p-toggle"
        defaultExpanded={true}
      />
    )
    fireEvent.click(screen.getByText("Plan 1/1").closest("button")!)
    expect(screen.getByText("Done A")).toBeInTheDocument()
  })

  it("auto-expands once when a plan is created live while streaming", () => {
    // Streaming starts with no plan, then a plan lands. The overlay
    // should pop open by itself the first time the plan appears.
    const { rerender } = renderWithIntl(
      <AgentPlanOverlay liveEntries={[]} isStreaming />
    )
    expect(screen.queryByText("Build step")).not.toBeInTheDocument()

    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <AgentPlanOverlay liveEntries={liveEntries} isStreaming />
      </NextIntlClientProvider>
    )
    expect(screen.getByText("Build step")).toBeInTheDocument()
  })

  it("stays collapsed when a streaming session is opened with a plan already present", () => {
    // Plan exists on the very first render (opening a mid-stream session), so
    // it must not auto-expand — only show the collapsed summary pill.
    renderWithIntl(<AgentPlanOverlay liveEntries={liveEntries} isStreaming />)
    expect(screen.getByText("Plan 0/1")).toBeInTheDocument()
    expect(screen.queryByText("Build step")).not.toBeInTheDocument()
  })

  it("does not auto-expand a non-streaming plan (e.g. opening a session)", () => {
    renderWithIntl(
      <AgentPlanOverlay entries={sampleEntries} planKey="p-open" />
    )
    expect(screen.getByText("Plan 1/3")).toBeInTheDocument()
    expect(screen.queryByText("First step")).not.toBeInTheDocument()
  })

  it("rotates a span wrapper instead of the SVG icon for a streaming in-progress step", () => {
    const { container } = renderWithIntl(
      <AgentPlanOverlay
        entries={sampleEntries}
        planKey="p-spin"
        defaultExpanded={true}
        isStreaming={true}
      />
    )
    const turning = container.querySelector(".animate-spin")
    expect(turning?.tagName).toBe("SPAN")
    expect(turning?.querySelector("svg")).not.toBeNull()
    expect(container.querySelector("svg.animate-spin")).toBeNull()
  })
})
