import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import en from "@/i18n/messages/en.json"
import { setCustomAgentDisplay } from "@/lib/custom-agents"
import type {
  ExtensionContributions,
  MountDeclarations,
} from "@/lib/extensions/types.gen"
import type { UsageLimitsSnapshot, UsageReport } from "@/lib/types"
import {
  LIMITS_HEADLINE_KEY,
  LIMITS_HOVER_PREVIEW_KEY,
  LIMITS_READOUT_KEY,
  LIMITS_SCOPED_DOT_KEY,
  useUsageViewPrefs,
} from "@/lib/usage-limits/view-prefs"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { ComposerUsageLimits } from "./composer-usage-limits"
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
    resetExtensionsStore()
    setCustomAgentDisplay([])
    useUsageLimitsStore.setState({ snapshot: null })
    useUsageViewPrefs.setState({
      readout: "used",
      statusBarHeadline: "primary",
      showScopedDot: true,
      hoverPreview: true,
    })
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

  it("titles custom multi-account reports distinctly and omits the Manual badge for on_activity cards", async () => {
    setCustomAgentDisplay([
      { agentType: "custom:claude-code-3", name: "Claude Code #3" },
    ])
    const multi: UsageLimitsSnapshot = {
      ...snapshot,
      reports: [
        {
          ...snapshot.reports[0],
          id: "claude:main",
          source: "claude",
          agents: ["claude_code"],
          account_label: "primary@example.com",
        },
        {
          ...snapshot.reports[0],
          id: "claude:slot3",
          source: "claude",
          agents: ["custom:claude-code-3"],
          account_label: "team@example.com",
        },
        {
          ...snapshot.reports[0],
          id: "antigravity:1",
          source: "antigravity",
          agents: ["antigravity"],
          account_label: "dev@example.com",
          refresh: "on_activity",
        },
      ],
    }
    h.snapshot.mockResolvedValue(multi)
    h.refresh.mockResolvedValue(multi)
    render(withIntl(<UsageLimitsPanel />))
    const cards = await screen.findAllByTestId("usage-limit-card")
    expect(cards).toHaveLength(3)
    const cardByHeading = (name: string) =>
      cards.find((card) => within(card).queryByRole("heading", { name }))!
    const agyCard = cardByHeading("Antigravity")
    const claudeMainCard = cardByHeading("Claude Code")
    const claudeSlot3Card = cardByHeading("Claude Code #3")
    expect(claudeMainCard).toBeDefined()
    expect(claudeSlot3Card).toBeDefined()
    expect(agyCard).toBeDefined()
    // Sole agent matches the heading (or canonical source agent), so the subtitle does not repeat "Used by ...".
    expect(
      within(claudeSlot3Card).queryByText(/Used by/)
    ).not.toBeInTheDocument()
    expect(within(agyCard).queryByText(/Used by/)).not.toBeInTheDocument()
    expect(
      within(agyCard).queryByText("Manual refresh")
    ).not.toBeInTheDocument()
    expect(
      within(agyCard).getByRole("button", { name: "Refresh" })
    ).toHaveAttribute("title", en.UsageLimits.refreshOnActivity)
  })

  it("lets the user choose the status bar figure and toggle the model sub-limit dot in limit settings", async () => {
    const user = userEvent.setup()
    render(withIntl(<UsageLimitsPanel />))
    await screen.findByTestId("usage-limit-card")

    await user.click(screen.getByRole("button", { name: "Limit settings" }))
    const dialog = await screen.findByRole("dialog")

    const dotSwitch = within(dialog).getByRole("switch", {
      name: "Model sub-limit indicator",
    })
    expect(dotSwitch).toBeChecked()
    expect(dotSwitch).not.toBeDisabled()

    await user.click(dotSwitch)
    expect(dotSwitch).not.toBeChecked()
    expect(useUsageViewPrefs.getState().showScopedDot).toBe(false)
    expect(localStorage.getItem(LIMITS_SCOPED_DOT_KEY)).toBe("false")

    const hoverSwitch = within(dialog).getByRole("switch", {
      name: "Preview on hover",
    })
    expect(hoverSwitch).toBeChecked()
    await user.click(hoverSwitch)
    expect(hoverSwitch).not.toBeChecked()
    expect(useUsageViewPrefs.getState().hoverPreview).toBe(false)
    expect(localStorage.getItem(LIMITS_HOVER_PREVIEW_KEY)).toBe("false")

    const headlineTrigger = within(dialog).getByRole("combobox", {
      name: "Status bar figure",
    })
    expect(headlineTrigger).toHaveTextContent("Account-wide")
    await user.click(headlineTrigger)
    await user.click(
      await screen.findByRole("option", { name: "Highest limit" })
    )
    expect(useUsageViewPrefs.getState().statusBarHeadline).toBe("highest")
    expect(localStorage.getItem(LIMITS_HEADLINE_KEY)).toBe("highest")
    // Highest limit already displays model sub-limits directly, so the dot switch disables.
    expect(dotSwitch).toBeDisabled()

    // Cross-window storage events sync the preferences back cleanly.
    act(() => {
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: LIMITS_HEADLINE_KEY,
          newValue: "session",
        })
      )
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: LIMITS_SCOPED_DOT_KEY,
          newValue: "true",
        })
      )
    })
    await waitFor(() => {
      expect(useUsageViewPrefs.getState().statusBarHeadline).toBe("session")
      expect(useUsageViewPrefs.getState().showScopedDot).toBe(true)
    })
    expect(dotSwitch).not.toBeDisabled()
    expect(dotSwitch).toBeChecked()
  })
})

describe("UsageLimitsPanel with an extension's usage source", () => {
  /** One account of `acme.usage`'s source "acme", as the backend sends it. */
  const extensionReport: UsageReport = {
    ...snapshot.reports[0],
    id: "ext:acme.usage:acme#team",
    source: "extension",
    provider_name: "Acme AI (backend)",
    account_label: "team@acme.test",
    plan_label: null,
    agents: [],
    state: {
      kind: "available",
      windows: [
        {
          id: "ext:weekly",
          kind: "other",
          label: "Weekly quota",
          scope_label: null,
          used_percent: 42,
          resets_at: resetsAt,
          duration_mins: null,
          model_scope: [],
        },
      ],
      balances: [],
      reset_credits: null,
    },
    extension: { instance: "acme.usage", source: "acme" },
  }

  const acme: ExtensionContributions & { mounts: MountDeclarations } = {
    instance: "acme.usage",
    activation: "a1",
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: "Acme" },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [],
    statusBar: [],
    navBadges: [],
    mounts: {
      usageSources: [{ id: "acme", title: { en: "Acme AI", ja: "エーアイ" } }],
    },
  }

  const withExtension: UsageLimitsSnapshot = {
    ...snapshot,
    reports: [extensionReport],
    agents: [],
  }

  beforeEach(() => {
    vi.clearAllMocks()
    localStorage.clear()
    resetExtensionsStore()
    useUsageLimitsStore.setState({ snapshot: null })
    useUsageViewPrefs.setState({
      readout: "used",
      statusBarHeadline: "primary",
      showScopedDot: true,
      hoverPreview: true,
    })
    h.snapshot.mockResolvedValue(withExtension)
    h.refresh.mockResolvedValue(withExtension)
  })

  it("names the source by its declaration and says which extension it is from", async () => {
    useExtensionsStore.setState({
      enabled: true,
      phase: "ready",
      extensions: new Map([["acme.usage", acme]]),
    })
    const user = userEvent.setup()
    render(withIntl(<UsageLimitsPanel />))
    const card = await screen.findByTestId("usage-limit-card")
    expect(
      within(card).getByRole("heading", { name: "Acme AI" })
    ).toBeInTheDocument()
    expect(within(card).getByText("From extension Acme")).toBeInTheDocument()
    expect(within(card).queryByText("Model provider")).not.toBeInTheDocument()
    // The extension's own label, as it is.
    expect(within(card).getByText("Weekly quota")).toBeInTheDocument()
    expect(within(card).getByText("42% used")).toBeInTheDocument()
    // A refresh names the account's report; the backend reads its source.
    await user.click(within(card).getByRole("button", { name: "Refresh" }))
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({
        ids: ["ext:acme.usage:acme#team"],
        manual: true,
      })
    )
  })

  it("falls back to the backend's title while the store does not list the extension", async () => {
    render(withIntl(<UsageLimitsPanel />))
    const card = await screen.findByTestId("usage-limit-card")
    expect(
      within(card).getByRole("heading", { name: "Acme AI (backend)" })
    ).toBeInTheDocument()
    expect(within(card).queryByText(/From extension/)).not.toBeInTheDocument()
    expect(within(card).queryByText("Model provider")).not.toBeInTheDocument()
  })
})

describe("ComposerUsageLimits with the session's own report", () => {
  function renderFor(
    disabled: UsageLimitsSnapshot["settings"]["disabled_agents"]
  ) {
    const seeded: UsageLimitsSnapshot = {
      ...snapshot,
      settings: { ...snapshot.settings, disabled_agents: disabled },
    }
    useUsageLimitsStore.setState({ snapshot: seeded })
    h.snapshot.mockResolvedValue(seeded)
    h.refresh.mockResolvedValue(seeded)
    render(
      withIntl(<ComposerUsageLimits agentType="codex" reportId="codex:1" />)
    )
  }

  beforeEach(() => {
    vi.clearAllMocks()
    localStorage.clear()
    resetExtensionsStore()
    useUsageViewPrefs.setState({
      readout: "used",
      statusBarHeadline: "primary",
      showScopedDot: true,
      hoverPreview: true,
    })
  })

  it("shows the report the session draws on", () => {
    renderFor([])
    expect(screen.getByTestId("composer-usage-limits")).toBeInTheDocument()
  })

  it("shows nothing for an agent whose reads are switched off", () => {
    renderFor(["codex"])
    expect(screen.queryByTestId("composer-usage-limits")).toBeNull()
    expect(h.refresh).not.toHaveBeenCalled()
  })
})
