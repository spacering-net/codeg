import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { resetAcpAgentsStore } from "@/hooks/use-acp-agents"
import en from "@/i18n/messages/en.json"
import { setCustomAgentDisplay } from "@/lib/custom-agents"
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
    setCustomAgentDisplay([])
    useUsageLimitsStore.setState({ snapshot: null })
    useUsageViewPrefs.setState({
      readout: "used",
      statusBarHeadline: "primary",
      showScopedDot: true,
      hoverPreview: true,
    })
  })

  afterEach(() => {
    vi.useRealTimers()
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

  it("previews on mouse hover after a short delay without stealing focus, pins on click, and ignores touch hover", async () => {
    const snap = snapshotWith(true)
    h.snapshot.mockResolvedValue(snap)
    h.refresh.mockResolvedValue(snap)
    const composer = document.createElement("input")
    document.body.appendChild(composer)
    composer.focus()
    try {
      renderSummary()
      const summary = await screen.findByTestId("usage-limits-status-summary")
      await screen.findAllByTestId("usage-limits-summary-item")
      composer.focus()
      expect(document.activeElement).toBe(composer)

      vi.useFakeTimers()

      // Touch pointer over/enter must not open a hover preview.
      const pointerEvent = (
        type: "pointerover" | "pointerout",
        pointerType: string
      ) => {
        const ev = new MouseEvent(type, { bubbles: true })
        Object.defineProperty(ev, "pointerType", { value: pointerType })
        return ev
      }
      fireEvent(summary, pointerEvent("pointerover", "touch"))
      act(() => {
        vi.advanceTimersByTime(500)
      })
      expect(
        screen.queryAllByTestId("usage-limits-summary-account")
      ).toHaveLength(0)

      // Mouse hover opens after 300ms hover intent delay and keeps focus in composer.
      fireEvent(summary, pointerEvent("pointerover", "mouse"))
      act(() => {
        vi.advanceTimersByTime(250)
      })
      expect(
        screen.queryAllByTestId("usage-limits-summary-account")
      ).toHaveLength(0)
      act(() => {
        vi.advanceTimersByTime(60)
      })
      expect(
        screen.getAllByTestId("usage-limits-summary-account")
      ).toHaveLength(3)
      expect(document.activeElement).toBe(composer)

      // Leaving trigger closes after grace period without pulling focus back to trigger.
      fireEvent(summary, pointerEvent("pointerout", "mouse"))
      act(() => {
        vi.advanceTimersByTime(200)
      })
      expect(
        screen.queryAllByTestId("usage-limits-summary-account")
      ).toHaveLength(0)
      expect(document.activeElement).toBe(composer)

      // Hover open again, then click to pin: leaving must keep the popover open.
      fireEvent(summary, pointerEvent("pointerover", "mouse"))
      act(() => {
        vi.advanceTimersByTime(320)
      })
      expect(
        screen.getAllByTestId("usage-limits-summary-account")
      ).toHaveLength(3)
      fireEvent.click(summary)
      fireEvent(summary, pointerEvent("pointerout", "mouse"))
      act(() => {
        vi.advanceTimersByTime(500)
      })
      expect(
        screen.getAllByTestId("usage-limits-summary-account")
      ).toHaveLength(3)

      // Clicking again closes the pinned popover.
      fireEvent.click(summary)
      expect(
        screen.queryAllByTestId("usage-limits-summary-account")
      ).toHaveLength(0)
    } finally {
      composer.remove()
    }
  })

  it("shows primary account headline with an amber dot for exhausted model sub-limits and distinguishes custom accounts", async () => {
    h.agents.mockResolvedValue([
      { agent_type: "claude_code", name: "Claude Code", sort_order: 0 },
      {
        agent_type: "custom:claude-code-3",
        name: "Claude Code #3",
        sort_order: 1,
      },
    ])
    setCustomAgentDisplay([
      { agentType: "custom:claude-code-3", name: "Claude Code #3" },
    ])
    const snap: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [
        {
          ...report("claude:main", "claude", [
            { ...win("weekly", 61), kind: "weekly", label: "Weekly" },
            {
              ...win("weekly_model:fable", 100),
              kind: "weekly",
              label: "Weekly",
              scope_label: "Fable",
              model_scope: ["fable"],
            },
          ]),
          agents: ["claude_code"],
        },
        {
          ...report("claude:slot3", "claude", [
            { ...win("weekly", 17), kind: "weekly", label: "Weekly" },
          ]),
          agents: ["custom:claude-code-3"],
          account_label: "team@example.com",
        },
      ],
    }
    h.snapshot.mockResolvedValue(snap)
    h.refresh.mockResolvedValue(snap)
    renderSummary()
    const summary = await screen.findByTestId("usage-limits-status-summary")
    await waitFor(() =>
      expect(
        screen
          .getAllByTestId("usage-limits-summary-item")
          .map((item) => item.querySelector(".tabular-nums")?.textContent)
      ).toEqual(["61%", "17%"])
    )
    expect(screen.getByTestId("usage-limits-scoped-dot")).toBeInTheDocument()
    expect(screen.getByTestId("usage-limits-summary-badge")).toHaveTextContent(
      "#3"
    )

    await userEvent.click(summary)
    expect(screen.getByText("Claude Code #3")).toBeInTheDocument()
    expect(screen.getByText("t•••@example.com")).toBeInTheDocument()

    // Popover header refresh triggers manual refresh for all reports.
    await userEvent.click(screen.getByRole("button", { name: "Refresh all" }))
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({ manual: true })
    )
  })

  it("respects statusBarHeadline mode and showScopedDot view preferences", async () => {
    const snap: UsageLimitsSnapshot = {
      ...snapshotWith(true),
      reports: [
        {
          ...report("claude:main", "claude", [
            { ...win("five_hour", 18), kind: "session", label: "5 hours" },
            { ...win("weekly", 61), kind: "weekly", label: "Weekly" },
            {
              ...win("weekly_model:fable", 100),
              kind: "weekly",
              label: "Weekly",
              scope_label: "Fable",
              model_scope: ["fable"],
            },
          ]),
          agents: ["claude_code"],
        },
      ],
    }
    h.snapshot.mockResolvedValue(snap)
    h.refresh.mockResolvedValue(snap)
    renderSummary()
    const summary = await screen.findByTestId("usage-limits-status-summary")
    await waitFor(() =>
      expect(
        screen.getByTestId("usage-limits-summary-item").textContent
      ).toContain("61%")
    )
    expect(screen.getByTestId("usage-limits-scoped-dot")).toBeInTheDocument()
    expect(summary).toHaveAttribute(
      "aria-label",
      expect.stringContaining("Fable")
    )

    // Turning off the model sub-limit dot removes both the dot and tooltip note.
    act(() => {
      useUsageViewPrefs.getState().setShowScopedDot(false)
    })
    expect(
      screen.queryByTestId("usage-limits-scoped-dot")
    ).not.toBeInTheDocument()
    expect(screen.getByTestId("usage-limits-summary-item")).not.toHaveAttribute(
      "title"
    )
    expect(summary).toHaveAttribute("aria-label", "Subscription limits")

    // Switching headline mode to "session" shows the 5-hour figure (18%).
    act(() => {
      useUsageViewPrefs.getState().setStatusBarHeadline("session")
    })
    expect(
      screen.getByTestId("usage-limits-summary-item").textContent
    ).toContain("18%")

    // Switching headline mode to "highest" shows the 100% model sub-limit without a redundant dot.
    act(() => {
      useUsageViewPrefs.getState().setShowScopedDot(true)
      useUsageViewPrefs.getState().setStatusBarHeadline("highest")
    })
    expect(
      screen.getByTestId("usage-limits-summary-item").textContent
    ).toContain("100%")
    expect(
      screen.queryByTestId("usage-limits-scoped-dot")
    ).not.toBeInTheDocument()
  })

  it("disables hover preview when hoverPreview pref is off while keeping click open", async () => {
    h.snapshot.mockResolvedValue(snapshotWith(true))
    h.refresh.mockResolvedValue(snapshotWith(true))
    useUsageViewPrefs.getState().setHoverPreview(false)
    renderSummary()
    const summary = await screen.findByTestId("usage-limits-status-summary")
    await waitFor(() =>
      expect(screen.getAllByTestId("usage-limits-summary-item")).toHaveLength(3)
    )

    vi.useFakeTimers()
    const hoverEvent = new MouseEvent("pointerover", { bubbles: true })
    Object.defineProperty(hoverEvent, "pointerType", { value: "mouse" })
    fireEvent(summary, hoverEvent)
    act(() => {
      vi.advanceTimersByTime(500)
    })
    expect(
      screen.queryAllByTestId("usage-limits-summary-account")
    ).toHaveLength(0)

    // Clicking still opens the popover.
    fireEvent.click(summary)
    expect(screen.getAllByTestId("usage-limits-summary-account")).toHaveLength(
      3
    )
  })
})
