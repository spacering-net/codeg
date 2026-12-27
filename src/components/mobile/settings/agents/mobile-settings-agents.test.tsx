/**
 * Settings → Agents on the phone: the desktop's page laid out a level at a
 * time — the agents, one agent's settings, one of its connections — each a
 * history entry of its own. The page stays one instance throughout, so what
 * it holds outlives going in and out.
 */
import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useCallback, useState } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { ready } from "@/components/agents/readiness-row/test-fixtures"
import { agentInfo } from "@/components/settings/agents/page/test-fixtures"
import { discardTexts } from "@/components/settings/agents/page/text-drafts"
import {
  claude,
  source,
} from "@/components/settings/agents/sources/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { acpListAgents, acpPreflight } from "@/lib/api"
import {
  listAgentReadiness,
  refreshAgentReadiness,
  upgradeAgents,
} from "@/lib/api/agent-readiness"
import { listSources } from "@/lib/api/sources"
import type { AgentType } from "@/lib/types"
import { resetSourcesForTest } from "@/stores/sources-store"

import { MobileLayoutProvider, type MobileLayout } from "../../mobile-layout"
import MobileSettingsAgents from "./mobile-settings-agents"

vi.mock("@/lib/api", async (orig) =>
  // A call a test doesn't set up never settles, and none reaches a backend.
  Object.fromEntries(
    Object.entries(await orig<Record<string, unknown>>()).map(
      ([name, value]) => [
        name,
        typeof value === "function"
          ? vi.fn(() => new Promise(() => {}))
          : value,
      ]
    )
  )
)

vi.mock("next/navigation", () => {
  const params = new URLSearchParams()
  return { useSearchParams: () => params }
})

vi.mock("@/lib/api/agent-readiness", () => ({
  applyReadinessFix: vi.fn(() => new Promise(() => {})),
  cancelAgentInstall: vi.fn(async () => {}),
  listAgentReadiness: vi.fn(async () => []),
  refreshAgentReadiness: vi.fn(async () => []),
  subscribeAgentReadiness: vi.fn(() => () => {}),
  upgradeAgents: vi.fn(async () => {}),
}))

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  getSourceEnv: vi.fn(() => new Promise(() => {})),
  listSources: vi.fn(async () => []),
  listUpgradeNotes: vi.fn(async () => []),
}))

vi.mock("@/lib/api/model-providers", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/model-providers")>()),
  listModelProviders: vi.fn(async () => []),
}))

vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async () => () => {}),
  onTransportReconnect: () => null,
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() },
}))

vi.mock("motion/react", async (orig) => ({
  ...(await orig<typeof import("motion/react")>()),
  ...(await import("@/components/settings/agents/page/test-motion"))
    .motionStandIn,
}))

const CLAUDE = agentInfo({ agent_type: "claude_code", name: "Claude Code" })
const GEMINI = agentInfo({
  agent_type: "gemini",
  name: "Gemini CLI",
  sort_order: 1,
  system_instructions_file_path: "/home/test/.gemini/GEMINI.md",
  system_instructions_content: "# As stored",
})
const GROK = agentInfo({ agent_type: "grok", name: "Grok", sort_order: 2 })

/** The Settings screen's part: the page's `sub` over a history of them,
 *  shown so a test can read it. */
function Screen({ initial }: { initial: string | null }) {
  const [entries, setEntries] = useState<(string | null)[]>([initial])
  const openSub = useCallback(
    (sub: string | null) => setEntries((prev) => [...prev, sub]),
    []
  )
  const replaceSub = useCallback(
    (sub: string | null) => setEntries((prev) => [...prev.slice(0, -1), sub]),
    []
  )
  const back = useCallback(
    () => setEntries((prev) => (prev.length > 1 ? prev.slice(0, -1) : prev)),
    []
  )
  return (
    <>
      <output data-testid="entries">{JSON.stringify(entries)}</output>
      <MobileSettingsAgents
        sub={entries[entries.length - 1]}
        openSub={openSub}
        replaceSub={replaceSub}
        back={back}
      />
    </>
  )
}

function renderPage(
  initial: string | null = null,
  layout: MobileLayout = "compact"
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <MobileUiProvider>
        <MobileLayoutProvider layout={layout}>
          <Screen initial={initial} />
        </MobileLayoutProvider>
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
}

const entries = (): (string | null)[] =>
  JSON.parse(screen.getByTestId("entries").textContent ?? "[]")

/** An agent's row; the settings of one never show it. */
const row = (name: string) =>
  screen.findByRole("button", { name, expanded: false })
const title = (name: string) => screen.findByRole("heading", { level: 1, name })
const press = (name: string | RegExp) =>
  userEvent.click(screen.getByRole("button", { name }))
const openTab = (name: string) =>
  userEvent.click(screen.getByRole("tab", { name }))

beforeEach(() => {
  vi.resetAllMocks()
  resetSourcesForTest()
  discardTexts()
  vi.spyOn(console, "warn").mockImplementation(() => {})
  vi.mocked(acpListAgents).mockResolvedValue([CLAUDE, GEMINI, GROK])
  vi.mocked(listAgentReadiness).mockResolvedValue([
    ready("claude_code"),
    ready("claude_code@work"),
    ready("claude_code@home"),
    ready("gemini"),
    ready("grok"),
  ])
  vi.mocked(listSources).mockResolvedValue([
    claude([
      source("claude_code@work", { name: "Work" }),
      source("claude_code@home", { name: "Home" }),
    ]),
  ])
})

afterEach(() => vi.restoreAllMocks())

describe("the agents", () => {
  it("are the page's own rows, under a bar with what its toolbar does", async () => {
    renderPage()
    await row("Claude Code")
    expect(await title("Agents")).toBeInTheDocument()
    expect(screen.getByRole("switch", { name: "Turn on Grok" })).toBeChecked()
    expect(acpPreflight).not.toHaveBeenCalled()

    await press("Re-detect all")
    expect(refreshAgentReadiness).toHaveBeenCalledWith(undefined)
    expect(
      screen.getByRole("button", { name: "Add custom agent" })
    ).toBeEnabled()
    // The guided setup is a window of the desktop's.
    expect(screen.queryByRole("button", { name: "Set up agents" })).toBeNull()
  })

  it("are upgraded together from that bar", async () => {
    vi.mocked(acpListAgents).mockResolvedValue([
      { ...GEMINI, registry_version: "2.0.0" },
      { ...GROK, registry_version: "2.0.0" },
    ])
    renderPage()
    await row("Gemini CLI")
    await press("Upgrade 2 agents")
    expect(upgradeAgents).not.toHaveBeenCalled()
    await userEvent.click(
      await screen.findByRole("button", { name: "Upgrade" })
    )
    expect(upgradeAgents).toHaveBeenCalledWith(["gemini", "grok"])
  })

  it("open on a screen of their own, and back keeps what was typed", async () => {
    renderPage()
    await userEvent.click(await row("Gemini CLI"))
    expect(entries()).toEqual([null, "gemini"])
    expect(await title("Gemini CLI")).toBeInTheDocument()
    await openTab("Instructions")
    const field = () => screen.getByLabelText("System Instructions")
    fireEvent.change(field(), { target: { value: "# Typed" } })

    // Nothing is lost by going back, so nothing is asked.
    await press("Back")
    expect(screen.queryByRole("alertdialog")).toBeNull()
    expect(entries()).toEqual([null])
    await userEvent.click(await row("Gemini CLI"))
    await openTab("Instructions")
    expect(field()).toHaveValue("# Typed")
    // One page all along: it was read and checked once.
    expect(acpListAgents).toHaveBeenCalledTimes(1)
    expect(acpPreflight).toHaveBeenCalledTimes(1)
  })
})

describe("a connection", () => {
  it("opens over the agent's settings, which stay under it", async () => {
    renderPage("claude_code")
    await userEvent.click(await screen.findByRole("button", { name: /^Work/ }))
    expect(entries()).toEqual(["claude_code", "claude_code/claude_code@work"])
    expect(await title("Work")).toBeInTheDocument()
    expect(await screen.findByLabelText("Name")).toHaveValue("Work")
    const settings = screen.getByRole("heading", {
      level: 2,
      name: "Claude Code",
    })
    expect(settings.closest("[inert]")).not.toBeNull()

    // The connection's own, drawn after the settings'.
    const [back] = screen.getAllByRole("button", { name: "Back" }).slice(-1)
    await userEvent.click(back)
    expect(entries()).toEqual(["claude_code"])
    expect(screen.queryByLabelText("Name")).toBeNull()
    expect(settings).toBeInTheDocument()
    expect(settings.closest("[inert]")).toBeNull()
  })

  it("is opened by an address, which falls back to the agent for one that is gone", async () => {
    const first = renderPage("claude_code/claude_code@home")
    expect(await title("Home")).toBeInTheDocument()
    first.unmount()

    renderPage("claude_code/claude_code@gone")
    await waitFor(() => expect(entries()).toEqual(["claude_code"]))
    expect(await title("Claude Code")).toBeInTheDocument()
  })
})

describe("an address", () => {
  it("opens an agent, and the list for one there isn't", async () => {
    const first = renderPage("grok")
    expect(await title("Grok")).toBeInTheDocument()
    expect(entries()).toEqual(["grok"])
    first.unmount()

    renderPage("nope")
    await waitFor(() => expect(entries()).toEqual([null]))
    expect(await row("Grok")).toBeInTheDocument()
  })
})

describe("on a wide screen", () => {
  const rowOf = (agentType: AgentType) =>
    document.querySelector<HTMLElement>(
      `[data-agent-type="${agentType}"] [data-row-name]`
    )!

  it("the settings are beside the agents, one entry for all of them", async () => {
    renderPage(null, "wide")
    await userEvent.click(await row("Grok"))
    expect(entries()).toEqual([null, "grok"])
    expect(
      await screen.findByRole("heading", { level: 2, name: "Grok" })
    ).toBeInTheDocument()

    await userEvent.click(rowOf("claude_code"))
    expect(entries()).toEqual([null, "claude_code"])
    await openTab("Connections")
    // A connection opens under its row there.
    const settings = within(screen.getByRole("tabpanel"))
    await userEvent.click(
      await settings.findByRole("button", { name: /^Work/ })
    )
    expect(entries()).toEqual([null, "claude_code/claude_code@work"])
    expect(await screen.findByLabelText("Name")).toHaveValue("Work")
    expect(await title("Agents")).toBeInTheDocument()

    // A second press on the open agent closes its settings.
    await userEvent.click(rowOf("claude_code"))
    expect(entries()).toEqual([null, null])
    expect(
      screen.queryByRole("heading", { level: 2, name: "Claude Code" })
    ).toBeNull()
  })
})
