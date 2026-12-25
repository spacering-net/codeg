/**
 * An agent's accounts on the phone: the Accounts section's own list in the
 * agent's details, and one account a level further (`sub=<kind>/<instance>`),
 * over the details, which stay where they were. The page is a stand-in with
 * the one part that matters here, the real section among its details.
 */
import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useCallback, useState, type ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import {
  deleteAgentInstance,
  listAgentInstances,
} from "@/lib/api/agent-instances"
import type { AgentType } from "@/lib/types"

import { MobileLayoutProvider, type MobileLayout } from "../../mobile-layout"
import MobileSettingsAgents from "./mobile-settings-agents"

const page = vi.hoisted(() => ({ mounts: 0 }))
vi.mock("@/components/settings/acp-agent-settings", async () => {
  const { useEffect } = await import("react")
  const { AgentAccountsSection } =
    await import("@/components/settings/agents/accounts")
  const kinds = ["claude_code", "codex"]
  function AcpAgentSettings({
    selectedAgentType,
    onSelectAgent,
    renderLayout,
  }: {
    selectedAgentType: AgentType | null
    onSelectAgent: (agentType: AgentType | null) => void
    renderLayout: (parts: AgentSettingsParts) => ReactNode
  }) {
    useEffect(() => {
      page.mounts += 1
    }, [])
    const known =
      selectedAgentType !== null && kinds.includes(selectedAgentType)
    return renderLayout({
      loading: false,
      toolbar: null,
      addCustomAgent: () => {},
      error: null,
      list: kinds.map((kind) => ({
        agent: { agent_type: kind },
        agentType: kind,
        name: `Agent ${kind}`,
        enabled: true,
        checking: false,
        status: "ready",
        statusLabel: "Ready",
        toneClass: "",
        readiness: null,
        fix: null,
        fixBusy: false,
        dirty: false,
      })),
      listContainer: () => {},
      selected: selectedAgentType,
      select: onSelectAgent,
      recheck: () => {},
      fix: () => {},
      reorder: {
        agents: kinds.map((kind) => ({ agent_type: kind })),
        preview: () => {},
        busy: false,
        dragging: null,
        setDragging: () => {},
        commit: () => {},
      },
      detail: known ? (
        <div>
          <input aria-label="Page draft" />
          <AgentAccountsSection kind={selectedAgentType} />
        </div>
      ) : null,
      dialogs: null,
    } as unknown as AgentSettingsParts)
  }
  return { AcpAgentSettings }
})
vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: vi.fn(),
  createAgentInstance: vi.fn(),
  updateAgentInstance: vi.fn(),
  setAgentBackupOrder: vi.fn(),
  deleteAgentInstance: vi.fn(),
  getAgentAccountModes: vi.fn(async () => ["separate_folder"]),
  getAgentInstanceEnv: vi.fn(async () => ({})),
  getAutoSwitchOnLimit: vi.fn(async () => false),
  setAutoSwitchOnLimit: vi.fn(),
  repairAgentInstanceSharing: vi.fn(),
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: vi.fn(async () => []),
  refreshAgentReadiness: vi.fn(async () => []),
  applyReadinessFix: vi.fn(),
  subscribeAgentReadiness: vi.fn(() => () => {}),
}))
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: () => null,
}))
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

const A = enMessages.AgentAccounts

/** The Settings screen's part: the page's `sub` over a history of them. */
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

function renderPage(initial: string | null, layout: MobileLayout = "compact") {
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

/** The screen an account is on: the one its header names. */
async function accountScreen(name: string): Promise<HTMLElement> {
  const heading = await screen.findByRole("heading", { level: 1, name })
  const element = heading.closest<HTMLElement>(".absolute")
  if (!element) throw new Error(`${name} has no screen of its own`)
  return element
}

const row = (name: RegExp) => screen.findByRole("button", { name })

beforeEach(() => {
  page.mounts = 0
  vi.mocked(listAgentInstances).mockReset()
  vi.mocked(listAgentInstances).mockResolvedValue([
    { id: "claude_code", name: "Claude Code", enabled: true },
    {
      id: "claude_code@work",
      name: "Work",
      enabled: true,
      account_mode: "separate_folder",
    },
    { id: "codex", name: "Codex", enabled: true },
  ])
  vi.mocked(deleteAgentInstance).mockReset()
})

describe("an agent's accounts on the phone", () => {
  it("goes agents → agent → account and back, the page one instance throughout", async () => {
    const user = userEvent.setup()
    renderPage(null)
    await user.click(
      await screen.findByRole("button", { name: "Agent claude_code" })
    )
    await user.type(screen.getByLabelText("Page draft"), "kept")

    await user.click(await row(/^Work/))
    expect(entries()).toEqual([
      null,
      "claude_code",
      "claude_code/claude_code@work",
    ])
    const account = await accountScreen("Work")
    expect(within(account).getByLabelText(A.fields.name)).toHaveValue("Work")
    // The details are under it, out of reach, not gone.
    const draft = screen.getByLabelText("Page draft")
    expect(account.contains(draft)).toBe(false)
    expect(draft.closest("[inert]")).not.toBeNull()

    await user.click(within(account).getByRole("button", { name: "Back" }))
    expect(entries()).toEqual([null, "claude_code"])
    expect(screen.queryByRole("heading", { level: 1, name: "Work" })).toBeNull()
    expect(screen.getByLabelText("Page draft")).toHaveValue("kept")
    expect(draft.closest("[inert]")).toBeNull()
    expect(page.mounts).toBe(1)
    expect(listAgentInstances).toHaveBeenCalledTimes(1)
  })

  it("opens the account an address names", async () => {
    renderPage("claude_code/claude_code")
    const account = await accountScreen("Claude Code")
    // The default account's: whether it is a backup, no name of its own.
    expect(within(account).getByLabelText(A.fields.backup)).toBeInTheDocument()
    expect(within(account).queryByLabelText(A.fields.name)).toBeNull()
  })

  it.each([
    ["an account it does not know", "claude_code/claude_code@nope"],
    ["another agent's account", "claude_code/codex"],
    ["no account at all", "claude_code/"],
  ])("falls back one level for %s", async (_, sub) => {
    renderPage(sub)
    await waitFor(() => expect(entries()).toEqual(["claude_code"]))
    expect(
      screen.getByRole("heading", { level: 1, name: "Agent claude_code" })
    ).toBeInTheDocument()
  })

  it("falls back to the agents for an agent it does not know", async () => {
    renderPage("nope/nope@work")
    await waitFor(() => expect(entries()).toEqual([null]))
  })

  it("goes back to the agent in place when the account is deleted", async () => {
    vi.mocked(deleteAgentInstance).mockResolvedValue(undefined)
    const user = userEvent.setup()
    renderPage("claude_code/claude_code@work")
    const account = await accountScreen("Work")
    await user.click(
      within(account).getByRole("button", { name: A.actions.delete })
    )
    const dialog = await screen.findByRole("alertdialog")
    await user.click(
      within(dialog).getByRole("button", { name: A.delete.confirm })
    )
    await waitFor(() => expect(entries()).toEqual(["claude_code"]))
    expect(deleteAgentInstance).toHaveBeenCalledWith("claude_code@work")
    expect(screen.queryByRole("button", { name: /^Work/ })).toBeNull()
  })

  it("opens an account under its row on a wide screen, in the same entry", async () => {
    const user = userEvent.setup()
    renderPage("claude_code", "wide")
    await user.click(await row(/^Work/))
    expect(entries()).toEqual(["claude_code/claude_code@work"])
    expect(await screen.findByLabelText(A.fields.name)).toHaveValue("Work")
    expect(screen.queryByRole("heading", { level: 1, name: "Work" })).toBeNull()

    await user.click(await row(/^Work/))
    expect(entries()).toEqual(["claude_code"])
    expect(screen.queryByLabelText(A.fields.name)).toBeNull()
  })
})
