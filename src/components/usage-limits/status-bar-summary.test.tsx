import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { resetAcpAgentsStore } from "@/hooks/use-acp-agents"
import en from "@/i18n/messages/en.json"
import type { UsageLimitsSnapshot, UsageReport, UsageWindow } from "@/lib/types"
import { useUsageViewPrefs } from "@/lib/usage-limits/view-prefs"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { UsageLimitsStatusSummary } from "./status-bar-summary"

const h = vi.hoisted(() => ({
  snapshot: vi.fn(),
  refresh: vi.fn(),
  setRoute: vi.fn(),
  agents: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  usageLimitsSnapshot: h.snapshot,
  usageLimitsRefresh: h.refresh,
  acpListAgents: h.agents,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async () => () => {},
  onTransportReconnect: () => () => {},
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ routeId: "home", setRoute: h.setRoute }),
}))

function win(id: string, used: number): UsageWindow {
  return {
    id,
    kind: "session",
    label: "Session",
    scope_label: null,
    used_percent: used,
    resets_at: null,
    duration_mins: 300,
    model_scope: [],
  }
}

function report(
  id: string,
  source: UsageReport["source"],
  windows: UsageWindow[]
): UsageReport {
  return {
    id,
    source,
    provider_name: null,
    account_label: null,
    plan_label: null,
    agents: [],
    state: { kind: "available", windows, balances: [], reset_credits: null },
    checked_at: null,
    succeeded_at: null,
    live_at: null,
    refresh: "auto",
    retry_at: null,
    next_read_at: null,
    fetching: false,
    rejections: [],
  }
}

function snapshotWith(statusBar: boolean): UsageLimitsSnapshot {
  return {
    generation: "g",
    revision: 1,
    settings: {
      enabled: true,
      interval_mins: 10,
      disabled_agents: [],
      status_bar: statusBar,
    },
    reports: [
      report("codex:1", "codex", [win("weekly", 41), win("five_hour", 92)]),
      report("claude:1", "claude", [win("five_hour", 71)]),
      report("kimi:1", "kimi", [win("five_hour", 12)]),
    ],
    agents: [],
  }
}

function renderSummary() {
  return render(
    <NextIntlClientProvider locale="en" messages={en}>
      <UsageLimitsStatusSummary />
    </NextIntlClientProvider>
  )
}

describe("UsageLimitsStatusSummary", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    resetAcpAgentsStore()
    h.agents.mockResolvedValue([])
    localStorage.clear()
    useUsageLimitsStore.setState({ snapshot: null })
    useUsageViewPrefs.setState({ readout: "used" })
  })

  it("lists the accounts in the agents' order; a click opens the bubble", async () => {
    h.snapshot.mockResolvedValue(snapshotWith(true))
    h.refresh.mockResolvedValue(snapshotWith(true))
    h.agents.mockResolvedValue(
      ["kimi_code", "claude_code", "codex"].map((agent_type, sort_order) => ({
        agent_type,
        name: agent_type,
        sort_order,
      }))
    )
    renderSummary()
    const summary = await screen.findByTestId("usage-limits-status-summary")
    await waitFor(() =>
      expect(
        screen
          .getAllByTestId("usage-limits-summary-item")
          .map((item) => item.textContent?.match(/\d+%/)?.[0])
      ).toEqual(["12%", "71%", "92%"])
    )
    expect(summary).not.toHaveTextContent("Limits")
    // Showing counts as a look: due reads are asked for.
    await waitFor(() => expect(h.refresh).toHaveBeenCalled())

    await userEvent.click(summary)
    const accounts = screen.getAllByTestId("usage-limits-summary-account")
    expect(accounts).toHaveLength(3)
    expect(
      within(accounts[2])
        .getAllByRole("progressbar")
        .map((bar) => bar.getAttribute("aria-valuenow"))
    ).toEqual(["92", "41"])
    expect(h.setRoute).not.toHaveBeenCalled()

    await userEvent.click(
      screen.getByRole("button", { name: "Open the limits page" })
    )
    expect(h.setRoute).toHaveBeenCalledWith("usageLimits")
  })

  it.each([
    { readout: "used", cursor: 37, other: 100 },
    { readout: "left", cursor: 63, other: 0 },
  ] as const)(
    "shows Cursor model pools in fixed order with $readout percentages",
    async ({ readout, cursor, other }) => {
      const snapshot = {
        ...snapshotWith(true),
        reports: [
          report("cursor:1", "cursor", [
            {
              ...win("cursor:api", 100),
              kind: "monthly",
              scope_label: "Other models",
            },
            {
              ...win("cursor:auto", 37),
              kind: "monthly",
              scope_label: "Cursor models",
            },
            { ...win("monthly", 47), kind: "monthly" },
          ]),
        ],
      }
      h.snapshot.mockResolvedValue(snapshot)
      h.refresh.mockResolvedValue(snapshot)
      useUsageViewPrefs.setState({ readout })
      renderSummary()
      const summary = await screen.findByTestId("usage-limits-status-summary")
      const headline = within(summary).getByText(`${cursor}%`)
      expect(headline).toBeVisible()
      expect(headline).not.toHaveClass("text-destructive")

      await userEvent.click(summary)
      const bars = screen.getAllByRole("progressbar")
      expect(bars).toHaveLength(2)
      expect(bars[0]).toHaveAccessibleName("Monthly · Cursor models")
      expect(bars[0]).toHaveAttribute("aria-valuenow", String(cursor))
      expect(bars[1]).toHaveAccessibleName("Monthly · Other models")
      expect(bars[1]).toHaveAttribute("aria-valuenow", String(other))
      expect(screen.getByText(`${other}% ${readout}`)).toHaveClass(
        "text-destructive"
      )
    }
  )

  it("keeps stale figures in the popover only", async () => {
    const stale = report("codex:1", "codex", [])
    stale.state = {
      kind: "unavailable",
      problem: { kind: "not_signed_in" },
      last: { windows: [win("weekly", 99)], balances: [], reset_credits: null },
    }
    const snapshot = { ...snapshotWith(true), reports: [stale] }
    h.snapshot.mockResolvedValue(snapshot)
    h.refresh.mockResolvedValue(snapshot)
    renderSummary()
    const summary = await screen.findByTestId("usage-limits-status-summary")
    expect(summary).toHaveTextContent("Limits")
    await userEvent.click(summary)
    expect(screen.getByRole("progressbar")).toHaveAttribute(
      "aria-valuenow",
      "99"
    )
  })

  it("says Limits without accounts, opens the page, and keeps looking for logins", async () => {
    const empty = { ...snapshotWith(true), reports: [] }
    h.snapshot.mockResolvedValue(empty)
    h.refresh.mockResolvedValue(empty)
    renderSummary()
    await waitFor(() => expect(h.refresh).toHaveBeenCalled())
    const summary = screen.getByTestId("usage-limits-status-summary")
    expect(summary).toHaveTextContent("Limits")

    await userEvent.click(summary)
    expect(h.setRoute).toHaveBeenCalledWith("usageLimits")
  })

  it("is gone, and asks for no reads, when switched off", async () => {
    h.snapshot.mockResolvedValue(snapshotWith(false))
    renderSummary()
    await waitFor(() =>
      expect(useUsageLimitsStore.getState().snapshot).not.toBeNull()
    )
    expect(
      screen.queryByTestId("usage-limits-status-summary")
    ).not.toBeInTheDocument()
    expect(h.refresh).not.toHaveBeenCalled()
  })
})
