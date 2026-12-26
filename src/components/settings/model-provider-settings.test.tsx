import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  list: vi.fn(),
  impact: vi.fn(),
  remove: vi.fn(),
  usage: vi.fn(),
  refreshUsage: vi.fn(),
  error: vi.fn(),
  handlers: new Map<string, (payload: unknown) => void>(),
}))

vi.mock("@/lib/api/model-providers", () => ({
  listModelProviders: h.list,
  getProviderDeleteImpact: h.impact,
  deleteModelProvider: h.remove,
}))
vi.mock("@/lib/api", () => ({
  usageLimitsSnapshot: h.usage,
  usageLimitsRefresh: h.refreshUsage,
  listProviderModels: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async (event: string, handler: (payload: unknown) => void) => {
    h.handlers.set(event, handler)
    return () => h.handlers.delete(event)
  },
  onTransportReconnect: () => null,
  openUrl: vi.fn(),
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [
      { agent_type: "claude_code", enabled: true },
      { agent_type: "codex", enabled: true },
    ],
    fresh: true,
  }),
}))
vi.mock("@/stores/sources-store", () => ({
  useSources: () => ({
    kinds: [
      { kind: "claude_code", add: { protocols: ["anthropic_messages"] } },
      { kind: "codex", add: { protocols: ["openai_responses"] } },
    ],
  }),
}))
vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: h.error, info: vi.fn() },
}))

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { SOURCES_CHANGED_EVENT } from "@/lib/api/sources"
import type {
  ModelProviderInfo,
  UsageLimitsSnapshot,
  UsageReport,
  UsageState,
} from "@/lib/types"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

import { ModelProviderSettings } from "./model-provider-settings"

function provider(over: Partial<ModelProviderInfo> = {}): ModelProviderInfo {
  return {
    id: 1,
    uid: "u1",
    name: "Relay",
    has_key: true,
    key_hint: "a1b2",
    no_key: false,
    billing: null,
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://relay.example/claude",
      },
    ],
    models: [],
    preset_id: null,
    sources: [],
    created_at: "",
    updated_at: "",
    ...over,
  }
}

function report(source: string, state: UsageState): UsageReport {
  return {
    id: source,
    source: "deep_seek",
    provider_name: null,
    account_label: null,
    plan_label: null,
    agents: ["claude_code"],
    sources: [source],
    state,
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

function usage(reports: UsageReport[]): UsageLimitsSnapshot {
  return {
    generation: "g",
    revision: 1,
    settings: {
      enabled: true,
      interval_mins: 5,
      disabled_agents: [],
      status_bar: false,
    },
    reports,
    agents: [],
  }
}

function renderPage(mobile = false) {
  const page = <ModelProviderSettings />
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {mobile ? <MobileUiProvider>{page}</MobileUiProvider> : page}
    </NextIntlClientProvider>
  )
  return userEvent.setup()
}

beforeEach(() => {
  vi.clearAllMocks()
  useUsageLimitsStore.setState({ snapshot: null })
  h.usage.mockResolvedValue(usage([]))
  h.list.mockResolvedValue([provider()])
})

describe("ModelProviderSettings", () => {
  for (const mobile of [false, true]) {
    it(`lists the providers in ${mobile ? "the phone UI" : "the desktop"}`, async () => {
      renderPage(mobile)
      expect(await screen.findByText("Relay")).toBeInTheDocument()
      expect(
        screen.getByRole("combobox", { name: "Filter by message format" })
      ).toBeInTheDocument()
      expect(screen.getByRole("button", { name: "New" })).toBeInTheDocument()
      expect(screen.getByText("Anthropic Messages")).toBeInTheDocument()
      expect(screen.getByText("Key …a1b2")).toBeInTheDocument()
      // Shown by CSS where the screen is narrow or touched; in the page
      // always, not only on hover.
      expect(
        screen.getByText("https://relay.example/claude")
      ).toBeInTheDocument()
    })
  }

  it("says how each is paid, what is left and which agents use it", async () => {
    h.list.mockResolvedValue([
      provider({
        preset_id: "deepseek",
        name: "DeepSeek",
        sources: [
          {
            instance: "claude_code@deepseek",
            name: "",
            protocol: "anthropic_messages",
          },
        ],
      }),
      provider({
        id: 2,
        name: "Coding plan",
        billing: "plan",
        sources: [
          {
            instance: "claude_code@plan",
            name: "",
            protocol: "anthropic_messages",
          },
          { instance: "codex@plan", name: "", protocol: "openai_responses" },
        ],
      }),
    ])
    h.usage.mockResolvedValue(
      usage([
        report("claude_code@deepseek", {
          kind: "available",
          windows: [],
          balances: [
            {
              id: "balance:USD",
              label: "Balance",
              unit: { kind: "currency", code: "USD" },
              used: null,
              remaining: 32.1,
              limit: null,
              topped_up: null,
              granted: null,
            },
          ],
          reset_credits: null,
        }),
        report("codex@plan", {
          kind: "available",
          windows: [
            {
              id: "five_hour",
              kind: "session",
              label: "Session",
              scope_label: null,
              used_percent: 40,
              resets_at: null,
              duration_mins: 300,
              model_scope: [],
            },
          ],
          balances: [],
          reset_credits: null,
        }),
      ])
    )
    renderPage()
    expect(await screen.findByText("Balance $32.10")).toBeInTheDocument()
    expect(screen.getByText("Pay as you go")).toBeInTheDocument()
    expect(screen.getByText("Used by Claude Code")).toBeInTheDocument()

    expect(screen.getByText("5 hours 60% left")).toBeInTheDocument()
    expect(screen.getByText("Plan")).toBeInTheDocument()
    expect(screen.getByText("Used by Claude Code, Codex")).toBeInTheDocument()
    // Opening the page doesn't have anything read again.
    expect(h.refreshUsage).not.toHaveBeenCalled()
  })

  it("tells a missing key from one that isn't needed", async () => {
    h.list.mockResolvedValue([
      provider({ has_key: false, key_hint: null }),
      provider({ id: 2, name: "Local", has_key: false, no_key: true }),
      provider({ id: 3, name: "Short", key_hint: null }),
    ])
    renderPage()
    expect(await screen.findByText("Key missing")).toBeInTheDocument()
    expect(screen.getByText("No key needed")).toBeInTheDocument()
    expect(screen.getByText("Key saved")).toBeInTheDocument()
  })

  it("shows only the ones that serve the format picked", async () => {
    h.list.mockResolvedValue([
      provider(),
      provider({
        id: 2,
        name: "Studio",
        endpoints: [{ protocol: "gemini", baseUrl: "https://studio.example" }],
      }),
    ])
    const user = renderPage()
    await screen.findByText("Relay")
    await user.click(
      screen.getByRole("combobox", { name: "Filter by message format" })
    )
    await user.click(await screen.findByRole("option", { name: "Gemini" }))
    expect(screen.getByText("Studio")).toBeInTheDocument()
    expect(screen.queryByText("Relay")).toBeNull()
  })

  it("offers a provider to the agents that could use it and don't yet", async () => {
    h.list.mockResolvedValue([
      provider({
        sources: [
          {
            instance: "claude_code@relay",
            name: "",
            protocol: "anthropic_messages",
          },
        ],
      }),
    ])
    const user = renderPage()
    await screen.findByText("Used by Claude Code")
    expect(screen.queryByRole("button", { name: "Use for…" })).toBeNull()

    // Who uses it changed on the agent's page.
    h.list.mockResolvedValue([provider()])
    act(() => h.handlers.get(SOURCES_CHANGED_EVENT)?.({ kind: "claude_code" }))
    await user.click(await screen.findByRole("button", { name: "Use for…" }))
    const dialog = within(
      await screen.findByRole("dialog", { name: "Use “Relay” for" })
    )
    expect(
      dialog.getByRole("checkbox", { name: /Claude Code/ })
    ).not.toBeChecked()
  })

  it("reads the list again when the window is come back to", async () => {
    renderPage()
    await screen.findByText("Relay")
    // Nobody uses it, so no agent's connections changed with it.
    h.list.mockResolvedValue([provider({ name: "Relay 2" })])
    act(() => void window.dispatchEvent(new Event("focus")))
    expect(await screen.findByText("Relay 2")).toBeInTheDocument()

    // What the user didn't ask for doesn't complain, and leaves the list.
    h.list.mockRejectedValue(new Error("offline"))
    await act(async () => void window.dispatchEvent(new Event("focus")))
    expect(screen.getByText("Relay 2")).toBeInTheDocument()
    expect(h.error).not.toHaveBeenCalled()
  })

  it("keeps an edit open whose provider was deleted meanwhile", async () => {
    const user = renderPage()
    await user.click(
      await screen.findByRole("button", { name: "Edit Provider" })
    )
    expect(await screen.findByLabelText("Name")).toHaveValue("Relay")
    h.list.mockResolvedValue([])
    await act(async () => void window.dispatchEvent(new Event("focus")))
    expect(screen.getByRole("dialog", { name: "Edit Provider" })).toBeVisible()
    expect(screen.getByLabelText("Name")).toHaveValue("Relay")
  })

  it("reads the list again once one is deleted", async () => {
    h.impact.mockResolvedValue({
      sources: [],
      conversations: 0,
      speech: false,
    })
    h.remove.mockResolvedValue(undefined)
    const user = renderPage()
    await user.click(await screen.findByRole("button", { name: "Delete" }))
    const question = within(
      await screen.findByRole("alertdialog", { name: "Delete “Relay”?" })
    )
    await question.findByText("No agent uses it.")
    h.list.mockResolvedValue([])
    await user.click(question.getByRole("button", { name: "Delete" }))
    expect(
      await screen.findByText("No model providers configured yet.")
    ).toBeInTheDocument()
    expect(h.remove).toHaveBeenCalledWith(1)
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
  })
})
