import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import en from "@/i18n/messages/en.json"
import type {
  ExtensionContributions,
  MountDeclarations,
} from "@/lib/extensions/types.gen"
import type { UsageLimitsSnapshot, UsageReport } from "@/lib/types"
import {
  LIMITS_READOUT_KEY,
  useUsageViewPrefs,
} from "@/lib/usage-limits/view-prefs"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { ComposerUsageLimits } from "./composer-usage-limits"
import { UsageReportIcon } from "./usage-limit-card"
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

describe("UsageReportIcon", () => {
  it("shows a provider by its mark, and by a wallet only without one", () => {
    const wallet = (source: UsageReport["source"]) =>
      render(
        withIntl(
          <UsageReportIcon
            report={{ ...snapshot.reports[0], source, agents: ["opencode"] }}
          />
        )
      ).container.querySelector(".lucide-wallet")
    expect(wallet("deep_seek")).toBeNull()
    expect(wallet("zhipu")).toBeNull()
    expect(wallet("mini_max")).toBeNull()
    expect(wallet("open_router")).not.toBeNull()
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
    useUsageViewPrefs.setState({ readout: "used" })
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
  const antigravityBase: UsageReport = {
    ...snapshot.reports[0],
    id: "antigravity:1",
    source: "antigravity",
    account_label: "alice@gmail.com",
    plan_label: "Pro",
    agents: ["antigravity"],
    refresh: "manual",
    state: { kind: "not_fetched" },
  }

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

  function renderManual(report: UsageReport) {
    const seeded: UsageLimitsSnapshot = {
      ...snapshot,
      reports: [report],
      agents: [
        {
          agent_type: "antigravity",
          status: { kind: "report", report_id: report.id },
        },
      ],
    }
    useUsageLimitsStore.setState({ snapshot: seeded })
    h.snapshot.mockResolvedValue(seeded)
    h.refresh.mockResolvedValue(seeded)
    const { unmount } = render(
      withIntl(
        <ComposerUsageLimits agentType="antigravity" reportId={report.id} />
      )
    )
    return { seeded, unmount }
  }

  beforeEach(() => {
    vi.clearAllMocks()
    localStorage.clear()
    resetExtensionsStore()
    useUsageViewPrefs.setState({ readout: "used" })
  })

  it("shows the report the session draws on", () => {
    renderFor([])
    const box = screen.getByTestId("composer-usage-limits")
    expect(box).toBeInTheDocument()
    expect(h.refresh).toHaveBeenCalledWith({ ids: ["codex:1"] })
    expect(within(box).queryByRole("button")).toBeNull()
  })

  it("shows nothing for an agent whose reads are switched off", () => {
    renderFor(["codex"])
    expect(screen.queryByTestId("composer-usage-limits")).toBeNull()
    expect(h.refresh).not.toHaveBeenCalled()
  })

  it("renders no refresh button for unavailable auto reports and hides not_fetched auto reports", async () => {
    const unavailableAuto: UsageLimitsSnapshot = {
      ...snapshot,
      reports: [
        {
          ...snapshot.reports[0],
          state: {
            kind: "unavailable",
            problem: { kind: "failed", message: "timeout" },
            last: null,
          },
        },
      ],
    }
    useUsageLimitsStore.setState({ snapshot: unavailableAuto })
    h.snapshot.mockResolvedValue(unavailableAuto)
    h.refresh.mockResolvedValue(unavailableAuto)
    const { unmount } = render(
      withIntl(<ComposerUsageLimits agentType="codex" reportId="codex:1" />)
    )
    const box = screen.getByTestId("composer-usage-limits")
    expect(box).toHaveTextContent("Could not read the limits: timeout")
    expect(within(box).queryByRole("button")).toBeNull()
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({ ids: ["codex:1"] })
    )
    unmount()

    h.refresh.mockClear()
    const unfetchedAuto: UsageLimitsSnapshot = {
      ...snapshot,
      reports: [{ ...snapshot.reports[0], state: { kind: "not_fetched" } }],
    }
    useUsageLimitsStore.setState({ snapshot: unfetchedAuto })
    h.snapshot.mockResolvedValue(unfetchedAuto)
    h.refresh.mockResolvedValue(unfetchedAuto)
    render(
      withIntl(<ComposerUsageLimits agentType="codex" reportId="codex:1" />)
    )
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({ ids: ["codex:1"] })
    )
    expect(screen.queryByTestId("composer-usage-limits")).toBeNull()
  })

  it("renders not_fetched manual report with refresh button and skips mount auto-refresh", async () => {
    const user = userEvent.setup()
    renderManual(antigravityBase)
    const box = screen.getByTestId("composer-usage-limits")
    expect(
      within(box).getByText(en.UsageLimits.notFetchedManual)
    ).toBeInTheDocument()
    expect(h.refresh).not.toHaveBeenCalled()

    const button = within(box).getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })
    await user.click(button)
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({
        ids: ["antigravity:1"],
        manual: true,
      })
    )
  })

  it("shows Checking and disabled spinning button for fetching and pending manual reports", async () => {
    const user = userEvent.setup()
    const { seeded } = renderManual(antigravityBase)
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
    await user.click(button)
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute("aria-busy", "true")
    expect(button.querySelector(".animate-spin")).not.toBeNull()
    expect(screen.getByText(en.UsageLimits.fetching)).toBeInTheDocument()

    resolveRefresh({
      ...seeded,
      revision: 2,
      reports: [{ ...antigravityBase, fetching: true }],
    })
    await waitFor(() =>
      expect(useUsageLimitsStore.getState().snapshot?.revision).toBe(2)
    )
    expect(button).toBeDisabled()
    expect(button).toHaveAttribute("aria-busy", "true")
    expect(button.querySelector(".animate-spin")).not.toBeNull()
    expect(screen.getByText(en.UsageLimits.fetching)).toBeInTheDocument()
  })

  it("shows header refresh button on available and unavailable manual reports", async () => {
    const user = userEvent.setup()
    const available: UsageReport = {
      ...antigravityBase,
      state: snapshot.reports[0].state,
    }
    const { unmount } = renderManual(available)
    const availBox = screen.getByTestId("composer-usage-limits")
    expect(within(availBox).getByText("92% used")).toBeInTheDocument()
    const availBtn = within(availBox).getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })
    await user.click(availBtn)
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({
        ids: ["antigravity:1"],
        manual: true,
      })
    )
    unmount()

    h.refresh.mockClear()
    const unavailable: UsageReport = {
      ...antigravityBase,
      state: {
        kind: "unavailable",
        problem: { kind: "failed", message: "boom" },
        last: null,
      },
    }
    renderManual(unavailable)
    const unavailBox = screen.getByTestId("composer-usage-limits")
    expect(unavailBox).toHaveTextContent("Could not read the limits: boom")
    const unavailBtn = within(unavailBox).getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })
    await user.click(unavailBtn)
    await waitFor(() =>
      expect(h.refresh).toHaveBeenCalledWith({
        ids: ["antigravity:1"],
        manual: true,
      })
    )
  })

  it("shows cooldown info and error toasts for manual refresh in ComposerUsageLimits", async () => {
    const user = userEvent.setup()
    const { seeded } = renderManual(antigravityBase)
    const button = screen.getByRole("button", {
      name: en.UsageLimits.refreshManual,
    })

    h.refresh.mockResolvedValueOnce({
      ...seeded,
      revision: 2,
      reports: [
        {
          ...antigravityBase,
          next_read_at: new Date(Date.now() + 39_900).toISOString(),
        },
      ],
    })
    await user.click(button)
    await waitFor(() =>
      expect(h.info).toHaveBeenCalledWith(
        "Checked a moment ago. Refresh again in 40 s."
      )
    )
    await waitFor(() => expect(button).not.toBeDisabled())

    h.refresh.mockRejectedValueOnce(new Error("request failed"))
    await user.click(button)
    await waitFor(() => expect(h.error).toHaveBeenCalledWith("request failed"))
    await waitFor(() => expect(button).not.toBeDisabled())
  })
})
