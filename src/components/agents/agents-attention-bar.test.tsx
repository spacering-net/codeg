import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  needsSignIn,
  notInstalled,
  readinessFor,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"

const api = vi.hoisted(() => ({
  acpListAgents: vi.fn(),
  agentsUpdated: () => {},
  getUpgradedAgents: vi.fn(),
  openWelcomePage: vi.fn(),
  listAgentReadiness: vi.fn(),
  subscribeAgentReadiness: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  acpListAgents: api.acpListAgents,
  openSettingsWindow: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async (_event: string, handler: () => void) => {
    api.agentsUpdated = handler
    return () => {}
  }),
  onTransportReconnect: () => null,
}))
vi.mock("@/lib/api/onboarding", () => ({
  getUpgradedAgents: api.getUpgradedAgents,
  openWelcomePage: api.openWelcomePage,
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: api.listAgentReadiness,
  refreshAgentReadiness: vi.fn(),
  applyReadinessFix: vi.fn(),
  subscribeAgentReadiness: api.subscribeAgentReadiness,
}))
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: () => null,
}))
vi.mock("@/components/settings/agents/install", () => ({
  useAgentFixDialogs: () => ({ handle: () => false, dialogs: null }),
}))

import { resetAcpAgentsStore } from "@/hooks/use-acp-agents"

import { AgentsAttentionBar } from "./agents-attention-bar"

const TEXT = "Some agents need attention"
let emit: (snapshot: ReadinessSnapshot) => void = () => {}

/** The agent list's rows, all on but the ones named. */
function agentList(...off: string[]) {
  return ["claude_code", "codex", "gemini"].map((agent_type, sort_order) => ({
    agent_type,
    name: agent_type,
    sort_order,
    enabled: !off.includes(agent_type),
  }))
}

function renderBar() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <AgentsAttentionBar />
    </NextIntlClientProvider>
  )
}

/** Renders the bar and lets what it asked for arrive. */
async function renderSettled() {
  const view = renderBar()
  await waitFor(() => {
    expect(api.listAgentReadiness).toHaveBeenCalled()
    expect(api.acpListAgents).toHaveBeenCalled()
  })
  await act(async () => {})
  return view
}

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  api.getUpgradedAgents.mockResolvedValue(["claude_code", "codex"])
  api.openWelcomePage.mockResolvedValue(undefined)
  api.acpListAgents.mockResolvedValue(agentList())
  api.listAgentReadiness.mockResolvedValue([
    ready("claude_code"),
    needsSignIn("codex"),
  ])
  api.subscribeAgentReadiness.mockImplementation(
    (listener: (snapshot: ReadinessSnapshot) => void) => {
      emit = listener
      return () => {}
    }
  )
})
afterEach(() => {
  cleanup()
  resetAcpAgentsStore()
})

describe("AgentsAttentionBar", () => {
  it("leads to the agent that isn't ready, until it is", async () => {
    renderBar()
    expect(await screen.findByText(TEXT)).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "View" }))
    expect(api.openWelcomePage).toHaveBeenCalledWith({ agent: "codex" })

    act(() => emit(ready("codex")))
    expect(screen.queryByText(TEXT)).toBeNull()
  })

  it("says nothing of agents never used, turned off, or all ready", async () => {
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      {
        ...notInstalled("codex"),
        launch: { type: "blocked", reason: "disabled" },
      },
      needsSignIn("gemini"),
      needsSignIn("codex@work"),
    ])
    await renderSettled()
    expect(screen.queryByText(TEXT)).toBeNull()
  })

  it("goes away when the agent is turned off", async () => {
    renderBar()
    await screen.findByText(TEXT)
    // Readiness says nothing new; only the agent list changes.
    api.acpListAgents.mockResolvedValue(agentList("codex"))
    act(() => api.agentsUpdated())
    await waitFor(() => expect(screen.queryByText(TEXT)).toBeNull())
  })

  it("waits for the list, and keeps what changed on its way", async () => {
    let answer: (list: ReadinessSnapshot[]) => void = () => {}
    api.listAgentReadiness.mockReturnValue(
      new Promise<ReadinessSnapshot[]>((resolve) => {
        answer = resolve
      })
    )
    await renderSettled()
    act(() => emit(needsSignIn("codex")))
    expect(screen.queryByText(TEXT)).toBeNull()

    // Read before the change: Codex was still being checked then.
    await act(async () =>
      answer([ready("claude_code"), readinessFor("codex", "checking")])
    )
    expect(await screen.findByText(TEXT)).toBeInTheDocument()
  })

  it("lists again once events arrive, for what changed before", async () => {
    let live: () => void = () => {}
    api.subscribeAgentReadiness.mockImplementation(
      (_listener: unknown, onLive: () => void) => {
        live = onLive
        return () => {}
      }
    )
    renderBar()
    await screen.findByText(TEXT)
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      ready("codex"),
    ])
    act(() => live())
    await waitFor(() => expect(screen.queryByText(TEXT)).toBeNull())
  })

  it("doesn't even look on a new install", async () => {
    api.getUpgradedAgents.mockResolvedValue([])
    renderBar()
    await act(async () => {})
    expect(api.listAgentReadiness).not.toHaveBeenCalled()
    expect(screen.queryByText(TEXT)).toBeNull()
  })

  it("waits until every used agent has been checked", async () => {
    api.listAgentReadiness.mockResolvedValue([
      readinessFor("claude_code", "checking"),
      needsSignIn("codex"),
    ])
    await renderSettled()
    expect(screen.queryByText(TEXT)).toBeNull()
    act(() => emit(ready("claude_code")))
    expect(await screen.findByText(TEXT)).toBeInTheDocument()
  })

  it("stays dismissed for the same agents and comes back for another", async () => {
    const { unmount } = await renderSettled()
    await userEvent.click(
      await screen.findByRole("button", { name: "Dismiss" })
    )
    expect(screen.queryByText(TEXT)).toBeNull()
    unmount()

    api.listAgentReadiness.mockClear()
    api.acpListAgents.mockClear()
    await renderSettled()
    expect(screen.queryByText(TEXT)).toBeNull()

    act(() => emit(notInstalled("claude_code")))
    expect(await screen.findByText(TEXT)).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "View" }))
    expect(api.openWelcomePage).toHaveBeenCalledWith({ agent: "claude_code" })
  })
})
