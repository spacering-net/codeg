/**
 * Antigravity talks a bound provider in either of two formats and keeps its
 * declared reasoning levels on the binding. The enable switch persists the
 * page's saved copy wholesale, so both have to reach that copy from the
 * panel's save — or a toggle would put the agent back on the format the draft
 * was built with, and drop the levels.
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
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { acpListAgents, acpUpdateAgentEnv, listModelProviders } from "@/lib/api"
import type { AcpAgentInfo, ModelProviderInfo } from "@/lib/types"

import { AcpAgentSettings } from "./acp-agent-settings"

vi.mock("@/lib/api", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>()
  // Every function is stubbed so nothing here can reach the real transport;
  // the calls the page makes on mount that these tests don't need simply
  // never settle.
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

const LEVELS =
  '{"models":[{"id":"gemini-4-hydrogen","levels":["low","high"],"defaultLevel":"high"}]}'

function antigravityAgent(): AcpAgentInfo {
  return {
    agent_type: "antigravity",
    skills_capable: true,
    registry_id: "antigravity-acp",
    registry_version: "1.0.0",
    supports_custom_version: false,
    name: "Google Antigravity",
    description: "",
    available: true,
    distribution_type: "system",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: null,
    host_tools_agent_mode: false,
    env: {
      AGY_AUTH_METHOD: "oauth-personal",
      AGY_LLM_GATEWAY_URL: "https://gw.test/v1",
      AGY_LLM_GATEWAY_API_KEY: "sk-gw",
    },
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
    model_provider_id: 5,
    model_provider_protocol: "openai_chat",
    model_provider_model: LEVELS,
    icon_url: null,
  }
}

const GATEWAY: ModelProviderInfo = {
  id: 5,
  name: "Gateway",
  api_key: "sk-gw",
  api_key_masked: "",
  endpoints: [
    { protocol: "openai_chat", baseUrl: "https://gw.test/v1" },
    { protocol: "gemini", baseUrl: "https://gw.test/gemini" },
  ],
  models: [],
  preset_id: null,
  bound_agents: [],
  created_at: "",
  updated_at: "",
}

describe("AcpAgentSettings — Antigravity's provider binding across saves", () => {
  let stored: AcpAgentInfo

  beforeEach(() => {
    vi.clearAllMocks()
    stored = antigravityAgent()
    vi.mocked(listModelProviders).mockResolvedValue([GATEWAY])
    // The backend as it is: what a save stores is what the next list returns.
    vi.mocked(acpListAgents).mockImplementation(async () => [stored])
    vi.mocked(acpUpdateAgentEnv).mockImplementation(
      async (_agentType, { enabled, env, binding }) => {
        stored = {
          ...stored,
          enabled,
          env,
          model_provider_id: binding?.modelProviderId ?? null,
          model_provider_protocol: binding?.modelProviderProtocol ?? null,
          model_provider_model: binding?.modelProviderModel ?? null,
        }
        return 0
      }
    )
  })

  it("keeps the format and the levels the panel saved when the agent is toggled", async () => {
    const user = userEvent.setup()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <AcpAgentSettings />
      </NextIntlClientProvider>
    )
    const m = enMessages.AcpAgentSettings.antigravity
    await screen.findByText(m.levels.title)

    const format = screen.getByText(enMessages.ModelProviderSettings.protocol, {
      selector: "label",
    })
    await user.click(
      within(format.parentElement as HTMLElement).getByRole("combobox")
    )
    await user.click(
      await screen.findByRole("option", {
        name: enMessages.ModelProviderSettings.protocols.gemini,
      })
    )
    await user.click(screen.getByRole("button", { name: m.save }))
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1))
    expect(vi.mocked(acpUpdateAgentEnv).mock.calls[0][1].binding).toEqual({
      modelProviderId: 5,
      modelProviderProtocol: "gemini",
      modelProviderModel: LEVELS,
    })

    await user.click(
      screen.getByRole("switch", { name: "Google Antigravity enable switch" })
    )
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(2))
    const [, toggle] = vi.mocked(acpUpdateAgentEnv).mock.calls[1]
    expect(toggle.enabled).toBe(false)
    expect(toggle.binding).toEqual({
      modelProviderId: 5,
      modelProviderProtocol: "gemini",
      modelProviderModel: LEVELS,
    })
  })

  /** Bound to a provider that no longer serves a format Antigravity talks,
   *  the panel falls back to GATEWAY, whose catalog-known model fills in
   *  levels — so the save drops the old provider's default model. */
  function onAnotherProvider() {
    stored = {
      ...antigravityAgent(),
      env: {
        AGY_AUTH_METHOD: "oauth-personal",
        AGY_ACP_DEFAULT_MODEL: "only-on-seven",
      },
      model_provider_id: 7,
      model_provider_model: null,
    }
    vi.mocked(listModelProviders).mockResolvedValue([
      { ...GATEWAY, models: [{ id: "gemini-3.8-flash" }] },
    ])
  }

  async function openAndSave(user: ReturnType<typeof userEvent.setup>) {
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <AcpAgentSettings />
      </NextIntlClientProvider>
    )
    const m = enMessages.AcpAgentSettings.antigravity
    await screen.findByText("gemini-3.8-flash")
    await user.click(screen.getByRole("button", { name: m.save }))
  }

  const toggle = (user: ReturnType<typeof userEvent.setup>) =>
    user.click(
      screen.getByRole("switch", { name: "Google Antigravity enable switch" })
    )

  it("drops the old provider's default model from the draft too", async () => {
    onAnotherProvider()
    const user = userEvent.setup()
    await openAndSave(user)
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1))
    expect(
      vi.mocked(acpUpdateAgentEnv).mock.calls[0][1].env
    ).not.toHaveProperty("AGY_ACP_DEFAULT_MODEL")

    await toggle(user)
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(2))
    expect(
      vi.mocked(acpUpdateAgentEnv).mock.calls[1][1].env
    ).not.toHaveProperty("AGY_ACP_DEFAULT_MODEL")
  })

  it("keeps a default model typed while that save was in flight", async () => {
    onAnotherProvider()
    let land: () => void = () => {}
    vi.mocked(acpUpdateAgentEnv).mockImplementationOnce(
      (_agentType, { enabled, env, binding }) =>
        new Promise<number>((resolve) => {
          land = () => {
            stored = {
              ...stored,
              enabled,
              env,
              model_provider_id: binding?.modelProviderId ?? null,
              model_provider_protocol: binding?.modelProviderProtocol ?? null,
              model_provider_model: binding?.modelProviderModel ?? null,
            }
            resolve(0)
          }
        })
    )
    const user = userEvent.setup()
    await openAndSave(user)
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(1))

    // The env vars live in Advanced.
    await user.click(
      screen.getByRole("button", { name: "Advanced", expanded: false })
    )
    const raw = screen.getByPlaceholderText(/KEY1=VALUE1/)
    fireEvent.change(raw, {
      target: {
        value:
          "AGY_AUTH_METHOD=oauth-personal\nAGY_ACP_DEFAULT_MODEL=gemini-3.8-flash-low",
      },
    })
    land()
    await waitFor(() =>
      expect(
        screen.getByRole("button", {
          name: enMessages.AcpAgentSettings.antigravity.save,
        })
      ).toBeEnabled()
    )

    // The editor still holds the typed model, as an unsaved change …
    expect((raw as HTMLTextAreaElement).value).toContain(
      "AGY_ACP_DEFAULT_MODEL=gemini-3.8-flash-low"
    )
    expect(
      screen.getByText(enMessages.AcpAgentSettings.saveBar.unsaved)
    ).toBeInTheDocument()

    // … so the switch, which stores only what is saved, leaves it out …
    await toggle(user)
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(2))
    expect(
      vi.mocked(acpUpdateAgentEnv).mock.calls[1][1].env
    ).not.toHaveProperty("AGY_ACP_DEFAULT_MODEL")

    // … and the page's Save stores it.
    await user.click(
      screen.getByRole("button", {
        name: enMessages.AcpAgentSettings.saveBar.save,
      })
    )
    await waitFor(() => expect(acpUpdateAgentEnv).toHaveBeenCalledTimes(3))
    expect(
      vi.mocked(acpUpdateAgentEnv).mock.calls[2][1].env.AGY_ACP_DEFAULT_MODEL
    ).toBe("gemini-3.8-flash-low")
  })
})
