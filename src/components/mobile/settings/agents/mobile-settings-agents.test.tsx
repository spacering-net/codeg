/**
 * Settings → Agents on the phone: the desktop's page laid out a level at a
 * time — the agents, then one agent's details as a history entry of its
 * own — with their order changed in a mode of its own. The page stays one
 * instance throughout, so what it holds outlives drilling in and out.
 */
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useCallback, useState, type ElementType } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import {
  acpDetectAgentLocalVersion,
  acpGetAgentStatus,
  acpListAgents,
  acpPreflight,
  acpReorderAgents,
  listModelProviders,
} from "@/lib/api"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { MobileLayoutProvider, type MobileLayout } from "../../mobile-layout"
import MobileSettingsAgents from "./mobile-settings-agents"

vi.mock("@/lib/api", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  // Every function is stubbed so nothing here can reach the real transport;
  // the calls the page makes that a test does not set up never settle.
  return Object.fromEntries(
    Object.entries(actual).map(([name, value]) => [
      name,
      typeof value === "function" ? vi.fn(() => new Promise(() => {})) : value,
    ])
  )
})
vi.mock("next/navigation", () => {
  const params = new URLSearchParams()
  return { useSearchParams: () => params }
})
vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  },
}))
// The rows read readiness (B7); the Accounts section has its phone levels in
// `mobile-agent-accounts.test.tsx`, the Trust records section its own tests:
// both stay quiet here.
const readiness = vi.hoisted(() => ({
  snapshots: [] as unknown[],
  /** The instances "Refresh check" detected again. */
  refreshed: [] as unknown[],
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: vi.fn(async () => readiness.snapshots),
  refreshAgentReadiness: vi.fn(async (instance?: unknown) => {
    readiness.refreshed.push(instance)
    return readiness.snapshots
  }),
  applyReadinessFix: vi.fn(() => new Promise(() => {})),
  subscribeAgentReadiness: vi.fn(() => () => {}),
}))
vi.mock("@/components/settings/agents/accounts", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/settings/agents/accounts")
  >()),
  AgentAccountsSection: () => null,
}))
vi.mock("@/components/settings/agents/sections/trust", () => ({
  AgentTrustSection: () => null,
}))

// jsdom does no layout, so motion never sees a dragged row pass another and a
// real drag cannot be driven here. The real Reorder components still render
// the list; these wrappers only hand the test the callbacks a drag fires.
const drag = vi.hoisted(() => ({
  values: [] as unknown[],
  reorder: null as ((next: unknown[]) => void) | null,
  drop: new Map<string, () => void>(),
}))
vi.mock("motion/react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("motion/react")>()
  const { createElement } = await import("react")
  function Group(props: Record<string, unknown>) {
    drag.values = props.values as unknown[]
    drag.reorder = props.onReorder as (next: unknown[]) => void
    return createElement(actual.Reorder.Group as ElementType, props)
  }
  function Item(props: Record<string, unknown>) {
    drag.drop.set(
      props["data-agent-type"] as string,
      props.onDragEnd as () => void
    )
    return createElement(actual.Reorder.Item as ElementType, props)
  }
  return { ...actual, Reorder: { Group, Item } }
})

function agent(overrides: Partial<AcpAgentInfo>): AcpAgentInfo {
  return {
    agent_type: "gemini",
    skills_capable: true,
    registry_id: "gemini",
    registry_version: "0.60.0",
    supports_custom_version: true,
    name: "Gemini CLI",
    description: "",
    available: true,
    distribution_type: "npx",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: "0.60.0",
    host_tools_agent_mode: false,
    env: {},
    config_json: null,
    config_file_path: null,
    codex_auth_json: null,
    cline_secrets_json: null,
    codex_config_toml: null,
    codex_model_catalog: null,
    codex_sandbox_settings: null,
    grok_config_toml: null,
    grok_settings: null,
    hermes_config_yaml: null,
    cursor_cli_config_json: null,
    cursor_settings: null,
    model_provider_id: null,
    icon_url: null,
    ...overrides,
  }
}

const GEMINI = agent({})
const GROK = agent({
  agent_type: "grok",
  registry_id: "grok-build",
  registry_version: "1.0.41",
  name: "Grok",
  sort_order: 1,
  installed_version: "1.0.41",
})

// Testing Library folds the placeholder's line break into a space.
const ENV_PLACEHOLDER = /KEY1=VALUE1/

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
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <MobileLayoutProvider layout={layout}>
          <Screen initial={initial} />
        </MobileLayoutProvider>
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
}

function entries(): (string | null)[] {
  return JSON.parse(screen.getByTestId("entries").textContent ?? "[]")
}

function rowOrder() {
  return Array.from(document.querySelectorAll("[data-agent-type]"), (element) =>
    element.getAttribute("data-agent-type")
  )
}

/** Reports a new order the way a drag does each time a row passes another. */
function dragTo(order: AgentType[]) {
  const reorder = drag.reorder
  if (!reorder) throw new Error("the agent list is not rendered")
  const byType = new Map(
    (drag.values as AcpAgentInfo[]).map((value) => [value.agent_type, value])
  )
  act(() => reorder(order.map((agentType) => byType.get(agentType))))
}

/** Ends the drag, which saves the new order. */
async function drop(agentType: AgentType) {
  const onDragEnd = drag.drop.get(agentType)
  if (!onDragEnd) throw new Error(`no list row for ${agentType}`)
  await act(async () => {
    onDragEnd()
  })
}

beforeEach(() => {
  // Reset, not just clear: a test's mockResolvedValue/mockImplementation must
  // not reach the next one — resetting puts every stubbed api function back
  // on its never-settling stub.
  vi.resetAllMocks()
  readiness.snapshots = []
  readiness.refreshed = []
  drag.values = []
  drag.reorder = null
  drag.drop.clear()
  vi.spyOn(console, "warn").mockImplementation(() => {})
  vi.mocked(acpListAgents).mockResolvedValue([GEMINI, GROK])
  vi.mocked(listModelProviders).mockResolvedValue([])
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe("MobileSettingsAgents", () => {
  it("opens an agent's details and comes back to the list with its draft and checks", async () => {
    vi.mocked(acpPreflight).mockImplementation(async (agentType) => ({
      agent_type: agentType,
      agent_name: "",
      passed: false,
      checks: [
        {
          check_id: "probe",
          label: "Probe check",
          status: "warn",
          message: "Something to look at.",
          fixes: [],
        },
      ],
      adapter: null,
    }))
    vi.mocked(acpDetectAgentLocalVersion).mockResolvedValue(null)
    vi.mocked(acpGetAgentStatus).mockImplementation(async (agentType) => ({
      agent_type: agentType,
      available: true,
      enabled: true,
      installed_version: null,
      is_acp_adapter: false,
    }))
    readiness.snapshots = [
      {
        instance: "gemini",
        launch: { type: "ready" },
        auth: "unknown",
        install: { type: "idle" },
      },
      {
        instance: "grok",
        launch: { type: "blocked", reason: "needs_sign_in" },
        auth: "signed_out",
        install: { type: "idle" },
        fix: "sign_in",
      },
    ]
    const user = userEvent.setup()
    renderPage()

    // The list: a row per agent, its readiness on its badge. A sign-in
    // Codeg can't tell (`unknown`) still reads as ready.
    await screen.findByRole("button", { name: "Gemini CLI" })
    expect(screen.getByRole("heading", { name: "Agents" })).toBeTruthy()
    expect(await screen.findByText("Ready")).toBeTruthy()
    expect(screen.getByText("Needs sign-in")).toBeTruthy()
    // With the one fix that asks for, and none where nothing is wrong.
    expect(screen.getByRole("button", { name: "Sign in: Grok" })).toBeTruthy()
    expect(screen.queryByRole("button", { name: /: Gemini CLI$/ })).toBeNull()
    // The checks run for an agent once it is opened, not for the list.
    expect(acpPreflight).not.toHaveBeenCalled()
    // No handles outside "Edit order".
    expect(
      screen.queryByRole("button", { name: "Drag to reorder Gemini CLI" })
    ).toBeNull()

    // In: the details are an entry of their own.
    await user.click(screen.getByRole("button", { name: "Gemini CLI" }))
    expect(entries()).toEqual([null, "gemini"])
    expect(
      screen.getByRole("heading", { level: 3, name: "Gemini CLI" })
    ).toBeTruthy()
    expect(await screen.findByText("Probe check")).toBeTruthy()
    expect(acpPreflight).toHaveBeenCalledTimes(1)
    // The env vars live in Advanced, folded until opened.
    await user.click(
      screen.getByRole("button", { name: "Advanced", expanded: false })
    )
    fireEvent.change(screen.getByPlaceholderText(ENV_PLACEHOLDER), {
      target: { value: "FOO=bar" },
    })

    // Out, and in again: the edit and the checks are where they were.
    await user.click(screen.getByRole("button", { name: "Back" }))
    expect(entries()).toEqual([null])
    expect(screen.getByRole("button", { name: "Edit order" })).toBeTruthy()
    await user.click(screen.getByRole("button", { name: "Gemini CLI" }))
    const env = screen.getByPlaceholderText(ENV_PLACEHOLDER)
    expect(env).toHaveProperty("value", "FOO=bar")
    expect(
      screen.getByText(enMessages.AcpAgentSettings.saveBar.unsaved)
    ).toBeTruthy()
    expect(screen.getByText("Probe check")).toBeTruthy()
    expect(acpPreflight).toHaveBeenCalledTimes(1)
    expect(acpListAgents).toHaveBeenCalledTimes(1)
  })

  it("checks an agent again from its row", async () => {
    vi.mocked(acpPreflight).mockImplementation(async (agentType) => ({
      agent_type: agentType,
      agent_name: "",
      passed: true,
      checks: [],
      adapter: null,
    }))
    vi.mocked(acpDetectAgentLocalVersion).mockResolvedValue(null)
    vi.mocked(acpGetAgentStatus).mockImplementation(async (agentType) => ({
      agent_type: agentType,
      available: true,
      enabled: true,
      installed_version: null,
      is_acp_adapter: false,
    }))
    const user = userEvent.setup()
    renderPage()
    await screen.findByRole("button", { name: "Grok" })
    const recheck = screen.getByRole("button", { name: "Refresh check Grok" })
    await waitFor(() => expect(recheck).toHaveProperty("disabled", false))
    expect(acpPreflight).not.toHaveBeenCalled()

    await user.click(recheck)
    // Detected again, and its checks run from scratch.
    expect(readiness.refreshed).toEqual(["grok"])
    expect(acpPreflight).toHaveBeenCalledTimes(1)
    expect(acpPreflight).toHaveBeenLastCalledWith("grok", true)
    // Checking an agent is not opening it.
    expect(entries()).toEqual([null])
  })

  it("changes the order in its own mode, where a tap opens nothing", async () => {
    vi.mocked(acpReorderAgents).mockResolvedValue(undefined)
    const user = userEvent.setup()
    renderPage()
    await screen.findByRole("button", { name: "Gemini CLI" })

    await user.click(screen.getByRole("button", { name: "Edit order" }))
    expect(
      screen.getByRole("button", { name: "Drag to reorder Gemini CLI" })
    ).toBeTruthy()
    // Neither adding an agent nor opening one while the order is edited.
    expect(
      screen.queryByRole("button", { name: "Add custom agent" })
    ).toBeNull()
    await user.click(screen.getByRole("button", { name: "Grok" }))
    expect(entries()).toEqual([null])

    dragTo(["grok", "gemini"])
    expect(rowOrder()).toEqual(["grok", "gemini"])
    await drop("gemini")
    await waitFor(() =>
      expect(acpReorderAgents).toHaveBeenCalledWith(["grok", "gemini"])
    )
    // The handles come back once the order is saved.
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Drag to reorder Gemini CLI" })
      ).toHaveProperty("disabled", false)
    )

    await user.click(screen.getByRole("button", { name: "Done" }))
    expect(
      screen.queryByRole("button", { name: "Drag to reorder Gemini CLI" })
    ).toBeNull()
    expect(rowOrder()).toEqual(["grok", "gemini"])
    await user.click(screen.getByRole("button", { name: "Grok" }))
    expect(entries()).toEqual([null, "grok"])
  })

  it("opens the details an address names, and falls back to the list for an agent it does not know", async () => {
    const first = renderPage("grok")
    expect(
      await screen.findByRole("heading", { level: 3, name: "Grok" })
    ).toBeTruthy()
    expect(screen.getByRole("heading", { level: 1, name: "Grok" })).toBeTruthy()
    first.unmount()

    renderPage("nope")
    await waitFor(() => expect(entries()).toEqual([null]))
    expect(screen.getByRole("button", { name: "Edit order" })).toBeTruthy()
  })

  it("keeps the list beside the details on a wide screen", async () => {
    const user = userEvent.setup()
    renderPage(null, "wide")
    await screen.findByText("Agent List")
    expect(
      screen.getByText(enMessages.MobileAgentSettings.chooseAgent)
    ).toBeTruthy()
    // The desktop's toolbar, but the way to the onboarding page: the phone
    // UI has none.
    expect(
      screen.getByRole("button", {
        name: enMessages.AcpAgentSettings.addCustomAgent,
      })
    ).toBeTruthy()
    expect(
      screen.queryByRole("button", {
        name: enMessages.AcpAgentSettings.setUpAgents,
      })
    ).toBeNull()

    const row = (agentType: AgentType) => {
      const element = document.querySelector<HTMLElement>(
        `[data-agent-type="${agentType}"]`
      )
      if (!element) throw new Error(`no list row for ${agentType}`)
      return element
    }
    await user.click(row("grok"))
    expect(entries()).toEqual([null, "grok"])
    // Another agent beside the list swaps the entry rather than adding one.
    await user.click(row("gemini"))
    expect(entries()).toEqual([null, "gemini"])
    expect(
      await screen.findByRole("heading", { level: 3, name: "Gemini CLI" })
    ).toBeTruthy()
  })
})
