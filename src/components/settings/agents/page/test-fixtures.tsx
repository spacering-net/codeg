import { render } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AcpAgentInfo } from "@/lib/types"

import {
  AgentPageProvider,
  type AgentPage,
  type ConfigChange,
} from "./use-agents"

/** An agent Codeg installs, there and on, unless `more` says otherwise. */
export function agentInfo(more: Partial<AcpAgentInfo> = {}): AcpAgentInfo {
  const type = more.agent_type ?? "gemini"
  return {
    agent_type: type,
    skills_capable: true,
    registry_id: type,
    registry_version: "1.0.0",
    supports_custom_version: true,
    name: type,
    description: "",
    available: true,
    distribution_type: "npx",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: "1.0.0",
    env: {},
    host_tools_agent_mode: false,
    config_json: null,
    config_file_path: null,
    codex_auth_json: null,
    codex_config_toml: null,
    codex_model_catalog: null,
    codex_sandbox_settings: null,
    hermes_config_yaml: null,
    grok_config_toml: null,
    grok_settings: null,
    cursor_cli_config_json: null,
    cursor_settings: null,
    icon_url: null,
    ...more,
  }
}

/** What a section of the page works with; every write succeeds, unless it
 *  can't be worked out on `agent`. */
export function agentPage(
  agent: AcpAgentInfo,
  more: Partial<AgentPage> = {}
): AgentPage {
  return {
    agent,
    refresh: vi.fn(async () => {}),
    writeEnv: vi.fn(async () => {}),
    replaceEnv: vi.fn(async () => {}),
    writeConfig: vi.fn(async (_agentType, change) => {
      change(agent)
    }),
    write: vi.fn(async (_agentType, work) => {
      await work(agent)
    }),
    save: vi.fn(async (pending) => {
      await pending
      return true
    }),
    ...more,
  }
}

/** What the `n`th change a section made of the agent's files comes to, on the
 *  agent as it is stored by then. */
export function configWritten(
  page: AgentPage,
  n = 0,
  agent: AcpAgentInfo = page.agent
): ConfigChange | null {
  const [, change] = vi.mocked(page.writeConfig).mock.calls[n]
  return change(agent)
}

/** Renders a section of `page`'s agent. */
export function showSection(page: AgentPage, section: ReactNode) {
  const tree = (now: AgentPage) => (
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <AgentPageProvider value={now}>{section}</AgentPageProvider>
    </NextIntlClientProvider>
  )
  const view = render(tree(page))
  return {
    ...view,
    /** The agent was read again. */
    show: (agent: AcpAgentInfo) => view.rerender(tree({ ...page, agent })),
  }
}
