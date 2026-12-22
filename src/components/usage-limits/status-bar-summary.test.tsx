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
  info: vi.fn(),
  error: vi.fn(),
}))

vi.mock("sonner", () => ({ toast: { info: h.info, error: h.error } }))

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
      report("codex:1", "codex", [win("five_hour", 92), win("weekly", 41)]),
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
    expect(screen.getAllByTestId("usage-limits-summary-account")).toHaveLength(
      3
    )
    expect(h.setRoute).not.toHaveBeenCalled()

    await userEvent.click(
      screen.getByRole("button", { name: "Open the limits page" })
    )
    expect(h.setRoute).toHaveBeenCalledWith("usageLimits")
  })

  it("puts an extension's account after the agents' and names it by its source", async () => {
    const base = snapshotWith(true)
    const extension: UsageReport = {
      ...report("ext:acme.usage:acme#team", "extension", [
        { ...win("ext:weekly", 55), kind: "other", label: "Weekly quota" },
      ]),
      provider_name: "Acme AI",
      extension: { instance: "acme.usage", source: "acme" },
    }
    const withExtension = {
      ...base,
      // First in the answer; the bar still lists it after the agents'.
      reports: [extension, ...base.reports],
    }
    h.snapshot.mockResolvedValue(withExtension)
    h.refresh.mockResolvedValue(withExtension)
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
      ).toEqual(["12%", "71%", "92%", "55%"])
    )

    await userEvent.click(summary)
    const accounts = screen.getAllByTestId("usage-limits-summary-account")
    expect(accounts).toHaveLength(4)
    expect(accounts[3]).toHaveTextContent("Acme AI")
    expect(accounts[3]).toHaveTextContent("Weekly quota")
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

  it("opens the popover for a sole unfetched manual account and refreshes it in place", async () => {
    const manual: UsageReport = {
      ...report("antigravity:1", "antigravity", []),
      agents: ["antigravity"],
      refresh: "manual",
      state: { kind: "not_fetched" },
    }
    const manualSnap: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [manual],
    }
    h.snapshot.mockResolvedValue(manualSnap)
    h.refresh.mockResolvedValue(manualSnap)
    renderSummary()

    const summary = await screen.findByTestId("usage-limits-status-summary")
    expect(summary).toHaveTextContent("Limits")

    await userEvent.click(summary)
    expect(h.setRoute).not.toHaveBeenCalled()
    expect(
      screen.getByText(en.UsageLimits.notFetchedManual)
    ).toBeInTheDocument()
    const button = screen.getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })

    h.refresh.mockClear()
    await userEvent.click(button)
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({
        ids: ["antigravity:1"],
        manual: true,
      })
    )
    // Popover stays open after clicking the refresh button.
    expect(
      screen.getByTestId("usage-limits-summary-account")
    ).toBeInTheDocument()
  })

  it("shows the refresh button only on manual accounts when mixed with auto accounts", async () => {
    const codex = report("codex:1", "codex", [win("five_hour", 40)])
    const manual: UsageReport = {
      ...report("antigravity:1", "antigravity", []),
      agents: ["antigravity"],
      refresh: "manual",
      state: { kind: "not_fetched" },
    }
    const mixed: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [codex, manual],
    }
    h.snapshot.mockResolvedValue(mixed)
    h.refresh.mockResolvedValue(mixed)
    renderSummary()

    const summary = await screen.findByTestId("usage-limits-status-summary")
    await userEvent.click(summary)
    const accounts = screen.getAllByTestId("usage-limits-summary-account")
    expect(accounts).toHaveLength(2)
    expect(within(accounts[0]).queryByRole("button")).toBeNull()
    expect(
      within(accounts[1]).getByRole("button", {
        name: en.UsageLimits.refreshManual,
      })
    ).toBeInTheDocument()
  })

  it("shows immediate pending feedback during refresh and respects snapshot fetching", async () => {
    const manual: UsageReport = {
      ...report("antigravity:1", "antigravity", []),
      agents: ["antigravity"],
      refresh: "manual",
      state: { kind: "not_fetched" },
    }
    const manualSnap: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [manual],
    }
    h.snapshot.mockResolvedValue(manualSnap)
    h.refresh.mockResolvedValue(manualSnap)
    renderSummary()

    const summary = await screen.findByTestId("usage-limits-status-summary")
    await userEvent.click(summary)
    const button = screen.getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })

    let resolveRefresh!: (value: UsageLimitsSnapshot) => void
    h.refresh.mockImplementationOnce(
      () =>
        new Promise<UsageLimitsSnapshot>((resolve) => {
          resolveRefresh = resolve
        })
    )
    await userEvent.click(button)
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute("aria-busy", "true")
    expect(button.querySelector(".animate-spin")).not.toBeNull()
    expect(screen.getByText(en.UsageLimits.fetching)).toBeInTheDocument()

    resolveRefresh({
      ...manualSnap,
      revision: 2,
      reports: [{ ...manual, fetching: true }],
    })
    await waitFor(() =>
      expect(useUsageLimitsStore.getState().snapshot?.revision).toBe(2)
    )
    // Remains busy because snapshot reports fetching: true.
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute("aria-busy", "true")
    expect(button.querySelector(".animate-spin")).not.toBeNull()
    expect(screen.getByText(en.UsageLimits.fetching)).toBeInTheDocument()
  })

  it("shows cooldown info and error toasts and re-enables the button after failure", async () => {
    const manual: UsageReport = {
      ...report("antigravity:1", "antigravity", []),
      agents: ["antigravity"],
      refresh: "manual",
      state: { kind: "not_fetched" },
    }
    const manualSnap: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [manual],
    }
    h.snapshot.mockResolvedValue(manualSnap)
    h.refresh.mockResolvedValue(manualSnap)
    renderSummary()

    const summary = await screen.findByTestId("usage-limits-status-summary")
    await userEvent.click(summary)
    const button = screen.getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })

    h.refresh.mockResolvedValueOnce({
      ...manualSnap,
      revision: 2,
      reports: [
        {
          ...manual,
          next_read_at: new Date(Date.now() + 39_900).toISOString(),
        },
      ],
    })
    await userEvent.click(button)
    await waitFor(() =>
      expect(h.info).toHaveBeenCalledWith(
        "Checked a moment ago. Refresh again in 40 s."
      )
    )
    await waitFor(() => expect(button).not.toBeDisabled())

    h.refresh.mockRejectedValueOnce(new Error("boom"))
    await userEvent.click(button)
    await waitFor(() => expect(h.error).toHaveBeenCalledWith("boom"))
    await waitFor(() => expect(button).not.toBeDisabled())
  })

  it("renders problem text and keeps the refresh button available for unavailable manual reports", async () => {
    const manual: UsageReport = {
      ...report("antigravity:1", "antigravity", []),
      agents: ["antigravity"],
      refresh: "manual",
      state: {
        kind: "unavailable",
        problem: { kind: "failed", message: "network down" },
        last: null,
      },
    }
    const manualSnap: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [manual],
    }
    h.snapshot.mockResolvedValue(manualSnap)
    h.refresh.mockResolvedValue(manualSnap)
    renderSummary()

    const summary = await screen.findByTestId("usage-limits-status-summary")
    await userEvent.click(summary)
    expect(
      screen.getByText("Could not read the limits: network down")
    ).toBeInTheDocument()
    const button = screen.getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })
    expect(button).not.toBeDisabled()
    h.refresh.mockClear()
    await userEvent.click(button)
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({
        ids: ["antigravity:1"],
        manual: true,
      })
    )
  })
})
