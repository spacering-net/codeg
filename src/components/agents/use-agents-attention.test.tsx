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
import type { KindSources, ReadinessSnapshot } from "@/lib/agent-contract"

const sources = vi.hoisted(() => ({
  kinds: [] as KindSources[] | null,
  error: null as string | null,
}))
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
vi.mock("@/stores/sources-store", () => ({
  useSources: () => ({ ...sources, current: null }),
}))
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: () => null,
}))
vi.mock("@/components/settings/agents/install", () => ({
  useAgentFixDialogs: () => ({ handle: () => false, dialogs: null }),
}))

import { resetAcpAgentsStore } from "@/hooks/use-acp-agents"

import { useAgentsAttention } from "./use-agents-attention"

const CODEX = "needing: codex"
const notice = () => screen.queryByText(/^needing/)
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

function Notice() {
  const attention = useAgentsAttention()
  if (!attention) return null
  return (
    <>
      <p>needing: {attention.agents.join(", ")}</p>
      <button onClick={attention.view}>View</button>
      <button onClick={attention.dismiss}>Dismiss</button>
    </>
  )
}

const page = () => (
  <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
    <Notice />
  </NextIntlClientProvider>
)

const renderNotice = () => render(page())

/** Codex, with what a new conversation gets. */
const codexThat = (next: object) =>
  ({ kind: "codex", sources: [], next, add: {} }) as unknown as KindSources

/** Renders the notice and lets what it asked for arrive. */
async function renderSettled() {
  const view = renderNotice()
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
  sources.kinds = []
  sources.error = null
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

describe("useAgentsAttention", () => {
  it("leads to the agent that isn't ready, until it is", async () => {
    renderNotice()
    expect(await screen.findByText(CODEX)).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "View" }))
    expect(api.openWelcomePage).toHaveBeenCalledWith({ agent: "codex" })

    act(() => emit(ready("codex")))
    expect(notice()).toBeNull()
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
    expect(notice()).toBeNull()
  })

  it("says nothing of one signed out in the terminal that runs on another connection", async () => {
    sources.kinds = [codexThat({ type: "picked", instance: "codex@glm" })]
    await renderSettled()
    expect(notice()).toBeNull()
  })

  it("names one whose only connection wants to be signed in to", async () => {
    sources.kinds = [
      codexThat({ type: "no_source", why: { type: "sign_in_needed" } }),
    ]
    renderNotice()
    expect(await screen.findByText(CODEX)).toBeInTheDocument()
  })

  // Turning them off is the user's choice, too.
  it("says nothing of one whose connections are all off", async () => {
    sources.kinds = [codexThat({ type: "no_source", why: { type: "all_off" } })]
    await renderSettled()
    expect(notice()).toBeNull()
  })

  it("waits for the connections, unless they can't be read", async () => {
    sources.kinds = null
    const { rerender } = await renderSettled()
    expect(notice()).toBeNull()
    sources.error = "no answer"
    rerender(page())
    expect(screen.getByText(CODEX)).toBeInTheDocument()
  })

  it("goes away when the agent is turned off", async () => {
    renderNotice()
    await screen.findByText(CODEX)
    // Readiness says nothing new; only the agent list changes.
    api.acpListAgents.mockResolvedValue(agentList("codex"))
    act(() => api.agentsUpdated())
    await waitFor(() => expect(notice()).toBeNull())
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
    expect(notice()).toBeNull()

    // Read before the change: Codex was still being checked then.
    await act(async () =>
      answer([ready("claude_code"), readinessFor("codex", "checking")])
    )
    expect(await screen.findByText(CODEX)).toBeInTheDocument()
  })

  it("lists again once events arrive, for what changed before", async () => {
    let live: () => void = () => {}
    api.subscribeAgentReadiness.mockImplementation(
      (_listener: unknown, onLive: () => void) => {
        live = onLive
        return () => {}
      }
    )
    renderNotice()
    await screen.findByText(CODEX)
    api.listAgentReadiness.mockResolvedValue([
      ready("claude_code"),
      ready("codex"),
    ])
    act(() => live())
    await waitFor(() => expect(notice()).toBeNull())
  })

  it("doesn't even look on a new install", async () => {
    api.getUpgradedAgents.mockResolvedValue([])
    renderNotice()
    await act(async () => {})
    expect(api.listAgentReadiness).not.toHaveBeenCalled()
    expect(notice()).toBeNull()
  })

  it("waits until every used agent has been checked", async () => {
    api.listAgentReadiness.mockResolvedValue([
      readinessFor("claude_code", "checking"),
      needsSignIn("codex"),
    ])
    await renderSettled()
    expect(notice()).toBeNull()
    act(() => emit(ready("claude_code")))
    expect(await screen.findByText(CODEX)).toBeInTheDocument()
  })

  it("stays dismissed for the same agents and comes back for another", async () => {
    const { unmount } = await renderSettled()
    await userEvent.click(
      await screen.findByRole("button", { name: "Dismiss" })
    )
    expect(notice()).toBeNull()
    unmount()

    api.listAgentReadiness.mockClear()
    api.acpListAgents.mockClear()
    await renderSettled()
    expect(notice()).toBeNull()

    act(() => emit(notInstalled("claude_code")))
    expect(await screen.findByText("needing: claude_code")).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "View" }))
    expect(api.openWelcomePage).toHaveBeenCalledWith({ agent: "claude_code" })
  })
})
