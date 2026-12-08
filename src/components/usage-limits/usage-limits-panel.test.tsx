import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import en from "@/i18n/messages/en.json"
import type { UsageLimitsSnapshot } from "@/lib/types"
import {
  LIMITS_READOUT_KEY,
  useUsageViewPrefs,
} from "@/lib/usage-limits/view-prefs"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { UsageLimitsPanel } from "./usage-limits-panel"

const h = vi.hoisted(() => ({
  snapshot: vi.fn(),
  refresh: vi.fn(),
  save: vi.fn(),
  info: vi.fn(),
  error: vi.fn(),
}))

vi.mock("sonner", () => ({ toast: { info: h.info, error: h.error } }))

vi.mock("@/lib/api", () => ({
  usageLimitsSnapshot: h.snapshot,
  usageLimitsRefresh: h.refresh,
  usageLimitsSaveSettings: h.save,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async () => () => {},
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [
      { agent_type: "codex", name: "Codex", enabled: true, available: true },
      { agent_type: "qoder", name: "Qoder", enabled: true, available: true },
      { agent_type: "kiro", name: "Kiro", enabled: true, available: false },
    ],
    fresh: true,
    refresh: vi.fn(),
  }),
}))

const resetsAt = new Date(Date.now() + (90 + 1) * 60_000).toISOString()

const snapshot: UsageLimitsSnapshot = {
  generation: "g",
  revision: 1,
  settings: {
    enabled: true,
    interval_mins: 10,
    disabled_agents: [],
    status_bar: true,
  },
  reports: [
    {
      id: "codex:1",
      source: "codex",
      provider_name: null,
      account_label: "alice@example.com",
      plan_label: "Plus",
      agents: ["codex"],
      state: {
        kind: "available",
        windows: [
          {
            id: "five_hour",
            kind: "session",
            label: "Session",
            scope_label: null,
            used_percent: 92,
            resets_at: resetsAt,
            duration_mins: 300,
            model_scope: [],
          },
        ],
        balances: [],
        reset_credits: 1,
      },
      checked_at: new Date().toISOString(),
      succeeded_at: new Date().toISOString(),
      live_at: null,
      refresh: "auto",
      retry_at: null,
      next_read_at: null,
      fetching: false,
      rejections: [],
    },
  ],
  agents: [
    { agent_type: "codex", status: { kind: "report", report_id: "codex:1" } },
    {
      agent_type: "qoder",
      status: { kind: "not_applicable", reason: { kind: "no_source" } },
    },
    {
      agent_type: "kiro",
      status: { kind: "not_applicable", reason: { kind: "no_source" } },
    },
  ],
}

function withIntl(children: React.ReactNode) {
  return (
    <NextIntlClientProvider locale="en" messages={en}>
      {children}
    </NextIntlClientProvider>
  )
}

describe("UsageLimitsPanel", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    localStorage.clear()
    useUsageLimitsStore.setState({ snapshot: null })
    useUsageViewPrefs.setState({ readout: "used" })
    h.snapshot.mockResolvedValue(snapshot)
    h.refresh.mockResolvedValue(snapshot)
  })

  it("draws a card per account and the agents without limits", async () => {
    render(withIntl(<UsageLimitsPanel />))
    const card = await screen.findByTestId("usage-limit-card")
    expect(
      within(card).getByRole("heading", { name: "Codex" })
    ).toBeInTheDocument()
    expect(within(card).getByText("Plus")).toBeInTheDocument()
    expect(within(card).getByText("92% used")).toBeInTheDocument()
    expect(within(card).getByText(/a•••@example.com/)).toBeInTheDocument()
    expect(
      within(card).getByText("1 reset credit available")
    ).toBeInTheDocument()
    // The page asks for whatever is due as soon as it opens.
    expect(h.refresh).toHaveBeenCalledWith()
    // Only agents this window lists: Kiro is not installed.
    const without = screen.getByTestId("usage-limits-not-applicable")
    expect(within(without).getAllByText("Qoder").length).toBeGreaterThan(0)
    expect(within(without).queryAllByText("Kiro")).toHaveLength(0)
  })

  it("reads as left when asked and remembers it", async () => {
    const user = userEvent.setup()
    render(withIntl(<UsageLimitsPanel />))
    await screen.findByTestId("usage-limit-card")
    await user.click(screen.getByRole("button", { name: "Left" }))
    expect(screen.getByText("8% left")).toBeInTheDocument()
    expect(localStorage.getItem(LIMITS_READOUT_KEY)).toBe("left")
  })

  it("refreshes one card by hand", async () => {
    const user = userEvent.setup()
    render(withIntl(<UsageLimitsPanel />))
    const card = await screen.findByTestId("usage-limit-card")
    await user.click(within(card).getByRole("button", { name: "Refresh" }))
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({ ids: ["codex:1"], manual: true })
    )
  })

  it("says when a refresh was skipped as too soon, and for how long", async () => {
    const user = userEvent.setup()
    render(withIntl(<UsageLimitsPanel />))
    const card = await screen.findByTestId("usage-limit-card")
    // The backend read nothing: the last read was moments ago.
    const skipped = {
      ...snapshot,
      revision: 2,
      reports: [
        {
          ...snapshot.reports[0],
          next_read_at: new Date(Date.now() + 39_500).toISOString(),
        },
      ],
    }
    h.refresh.mockResolvedValue(skipped)
    await user.click(within(card).getByRole("button", { name: "Refresh" }))
    await waitFor(() =>
      expect(h.info).toHaveBeenCalledWith(
        "Checked a moment ago. Refresh again in 40 s."
      )
    )
  })

  it("says nothing when the refresh started a read", async () => {
    const user = userEvent.setup()
    render(withIntl(<UsageLimitsPanel />))
    await screen.findByTestId("usage-limit-card")
    const started = {
      ...snapshot,
      revision: 2,
      reports: [
        {
          ...snapshot.reports[0],
          fetching: true,
          next_read_at: new Date(Date.now() + 60_000).toISOString(),
        },
      ],
    }
    h.refresh.mockResolvedValue(started)
    await user.click(screen.getByRole("button", { name: "Refresh all" }))
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({ ids: undefined, manual: true })
    )
    await waitFor(() =>
      expect(useUsageLimitsStore.getState().snapshot?.revision).toBe(2)
    )
    expect(h.info).not.toHaveBeenCalled()
  })
})
