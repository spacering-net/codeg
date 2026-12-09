import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import en from "@/i18n/messages/en.json"
import type { UsageLimitsSnapshot, UsageWindow } from "@/lib/types"
import { useUsageViewPrefs } from "@/lib/usage-limits/view-prefs"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { ComposerUsageLimits } from "./composer-usage-limits"

const h = vi.hoisted(() => ({
  snapshot: vi.fn(),
  refresh: vi.fn(),
  setRoute: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  usageLimitsSnapshot: h.snapshot,
  usageLimitsRefresh: h.refresh,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async () => () => {},
  onTransportReconnect: () => () => {},
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => ({
    routeId: "conversations",
    setRoute: h.setRoute,
  }),
}))

function win(overrides: Partial<UsageWindow> & { id: string }): UsageWindow {
  return {
    kind: "weekly",
    label: "Weekly",
    scope_label: null,
    used_percent: 25,
    resets_at: null,
    duration_mins: 10080,
    model_scope: [],
    ...overrides,
  }
}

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
      id: "claude:main",
      source: "claude",
      provider_name: null,
      account_label: null,
      plan_label: "Max",
      agents: ["claude_code"],
      state: {
        kind: "available",
        windows: [
          win({
            id: "weekly_model:fable",
            used_percent: 100,
            scope_label: "Fable",
            model_scope: ["fable"],
          }),
          win({
            id: "weekly_model:sonnet",
            used_percent: 42,
            scope_label: "Sonnet",
            model_scope: ["sonnet"],
          }),
          win({ id: "weekly", used_percent: 61 }),
          win({
            id: "five_hour",
            kind: "session",
            label: "Session",
            used_percent: 15,
            duration_mins: 300,
          }),
        ],
        balances: [],
        reset_credits: null,
      },
      checked_at: null,
      succeeded_at: null,
      live_at: null,
      refresh: "auto",
      retry_at: null,
      next_read_at: null,
      fetching: false,
      rejections: [],
    },
    {
      id: "claude:slot3",
      source: "claude",
      provider_name: null,
      account_label: null,
      plan_label: "Team",
      agents: ["custom:claude-code-3"],
      state: {
        kind: "available",
        windows: [win({ id: "weekly", used_percent: 17 })],
        balances: [],
        reset_credits: null,
      },
      checked_at: null,
      succeeded_at: null,
      live_at: null,
      refresh: "auto",
      retry_at: null,
      next_read_at: null,
      fetching: false,
      rejections: [],
    },
  ],
  agents: [
    {
      agent_type: "claude_code",
      status: { kind: "report", report_id: "claude:main" },
    },
    {
      agent_type: "custom:claude-code-3",
      status: { kind: "report", report_id: "claude:slot3" },
    },
  ],
}

describe("ComposerUsageLimits", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    h.snapshot.mockResolvedValue(snapshot)
    h.refresh.mockResolvedValue(snapshot)
    useUsageLimitsStore.setState({ snapshot })
    useUsageViewPrefs.setState({ readout: "used" })
  })

  it("orders primary account windows first, then scoped windows matching the active model", () => {
    render(
      <NextIntlClientProvider locale="en" messages={en}>
        <ComposerUsageLimits
          agentType="claude_code"
          modelId="claude-sonnet-4-6"
        />
      </NextIntlClientProvider>
    )
    const section = screen.getByTestId("composer-usage-limits")
    const bars = Array.from(section.querySelectorAll('[role="progressbar"]'))
    expect(bars.map((b) => b.getAttribute("aria-valuenow"))).toEqual([
      "15",
      "61",
      "42",
      "100",
    ])
  })

  it("resolves a custom isolated agent to its own account report", () => {
    render(
      <NextIntlClientProvider locale="en" messages={en}>
        <ComposerUsageLimits agentType="custom:claude-code-3" />
      </NextIntlClientProvider>
    )
    const section = screen.getByTestId("composer-usage-limits")
    expect(section).toHaveTextContent("Team")
    expect(section).toHaveTextContent("17% used")
    expect(section).not.toHaveTextContent("61% used")
  })
})
