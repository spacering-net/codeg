/**
 * Who picks the agent the page shows. Left to itself (the desktop's
 * `/settings/agents`) the page picks the first agent, follows `?agent=` and
 * keeps the user's choice; given `selectedAgentType` it shows that one only,
 * picks nothing itself and hands the user's choice to `onSelectAgent`. A
 * `renderLayout` gets the parts instead of the default list-beside-details.
 */
import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type MockInstance,
} from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { acpListAgents, listModelProviders } from "@/lib/api"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { AcpAgentSettings } from "./acp-agent-settings"
import type { AgentSettingsParts } from "./agents/agent-settings-parts"

vi.mock("@/lib/api", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  // Every function is stubbed so nothing here can reach the real transport;
  // the calls the panel makes that a test does not set up never settle.
  return Object.fromEntries(
    Object.entries(actual).map(([name, value]) => [
      name,
      typeof value === "function" ? vi.fn(() => new Promise(() => {})) : value,
    ])
  )
})
const nav = vi.hoisted(() => ({ params: new URLSearchParams() }))
vi.mock("next/navigation", () => ({ useSearchParams: () => nav.params }))
// Readiness (B7) and the Accounts / Trust records sections (C4, C5) have
// their own tests; here they stay quiet.
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: vi.fn(async () => []),
  refreshAgentReadiness: vi.fn(async () => []),
  applyReadinessFix: vi.fn(() => new Promise(() => {})),
  subscribeAgentReadiness: vi.fn(() => () => {}),
}))
vi.mock("@/components/settings/agents/accounts", () => ({
  AgentAccountsSection: () => null,
}))
vi.mock("@/components/settings/agents/sections/trust", () => ({
  AgentTrustSection: () => null,
}))
vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  },
}))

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

let scrollIntoView: MockInstance<Element["scrollIntoView"]>

function Providers({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {children}
    </NextIntlClientProvider>
  )
}

/** The agent whose details are shown, by their heading. */
function shownAgent(): string | null {
  for (const name of ["Gemini CLI", "Grok"]) {
    if (screen.queryByRole("heading", { level: 3, name })) return name
  }
  return null
}

function clickRow(agentType: AgentType) {
  const row = document.querySelector<HTMLElement>(
    `[data-agent-type="${agentType}"]`
  )
  if (!row) throw new Error(`no list row for ${agentType}`)
  return userEvent.setup().click(row)
}

beforeEach(() => {
  vi.resetAllMocks()
  nav.params = new URLSearchParams()
  scrollIntoView = vi.spyOn(Element.prototype, "scrollIntoView")
  vi.spyOn(console, "warn").mockImplementation(() => {})
  vi.mocked(acpListAgents).mockResolvedValue([GEMINI, GROK])
  vi.mocked(listModelProviders).mockResolvedValue([])
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe("AcpAgentSettings — left to itself", () => {
  it("shows the first agent, and the one the user picks", async () => {
    render(<AcpAgentSettings />, { wrapper: Providers })
    await screen.findByText("Agent List")
    await waitFor(() => expect(shownAgent()).toBe("Gemini CLI"))

    await clickRow("grok")
    await waitFor(() => expect(shownAgent()).toBe("Grok"))
  })

  it("follows ?agent=", async () => {
    nav.params = new URLSearchParams("agent=grok")
    render(<AcpAgentSettings />, { wrapper: Providers })
    await screen.findByText("Agent List")
    await waitFor(() => expect(shownAgent()).toBe("Grok"))
  })
})

describe("AcpAgentSettings — its owner picks the agent", () => {
  it("shows none until told, and hands the user's pick to its owner", async () => {
    const onSelectAgent = vi.fn()
    const { rerender } = render(
      <AcpAgentSettings
        selectedAgentType={null}
        onSelectAgent={onSelectAgent}
      />,
      { wrapper: Providers }
    )
    await screen.findByText("Agent List")
    expect(
      screen.getByText(enMessages.AcpAgentSettings.emptyNoAgent)
    ).toBeTruthy()
    expect(shownAgent()).toBeNull()

    await clickRow("grok")
    expect(onSelectAgent).toHaveBeenCalledWith("grok")
    // The pick is the owner's to make.
    expect(shownAgent()).toBeNull()

    rerender(
      <AcpAgentSettings
        selectedAgentType="grok"
        onSelectAgent={onSelectAgent}
      />
    )
    await waitFor(() => expect(shownAgent()).toBe("Grok"))
    // The owner lays its list out itself: the page does not scroll it.
    expect(scrollIntoView).not.toHaveBeenCalled()
  })

  it("leaves ?agent= to the desktop", async () => {
    nav.params = new URLSearchParams("agent=grok")
    const onSelectAgent = vi.fn()
    render(
      <AcpAgentSettings
        selectedAgentType={null}
        onSelectAgent={onSelectAgent}
      />,
      { wrapper: Providers }
    )
    await screen.findByText("Agent List")
    expect(shownAgent()).toBeNull()
    expect(onSelectAgent).not.toHaveBeenCalled()
  })

  it("shows an agent it does not know as none", async () => {
    render(<AcpAgentSettings selectedAgentType="nope" />, {
      wrapper: Providers,
    })
    await screen.findByText("Agent List")
    expect(shownAgent()).toBeNull()
  })
})

describe("AcpAgentSettings — renderLayout", () => {
  it("hands a layout the parts in place of the list beside the details", async () => {
    let latest: AgentSettingsParts | null = null
    const onSelectAgent = vi.fn()
    function renderLayout(parts: AgentSettingsParts) {
      latest = parts
      return parts.loading ? (
        <p>loading</p>
      ) : (
        <>
          <ul>
            {parts.list.map((listItem) => (
              <li key={listItem.agentType}>
                {`${listItem.name}: ${listItem.statusLabel}`}
              </li>
            ))}
          </ul>
          {parts.detail}
          {parts.dialogs}
        </>
      )
    }
    render(
      <AcpAgentSettings
        selectedAgentType="grok"
        onSelectAgent={onSelectAgent}
        renderLayout={renderLayout}
      />,
      { wrapper: Providers }
    )
    // Readiness came back with no snapshot for either.
    await screen.findByText("Gemini CLI: Unchecked")
    expect(screen.getByText("Grok: Unchecked")).toBeTruthy()
    expect(screen.queryByText("Agent List")).toBeNull()
    expect(shownAgent()).toBe("Grok")

    const parts = latest as AgentSettingsParts | null
    if (!parts) throw new Error("the layout was not rendered")
    expect(parts.selected).toBe("grok")
    expect(parts.reorder.agents.map((a) => a.agent_type)).toEqual([
      "gemini",
      "grok",
    ])
    parts.select("gemini")
    expect(onSelectAgent).toHaveBeenCalledWith("gemini")
  })
})
