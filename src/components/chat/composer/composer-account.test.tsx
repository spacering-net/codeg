import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useEffect, type ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  refreshAgentInstances,
  useAgentInstances,
} from "@/components/agents/instance-picker"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { InstanceSummary, SessionView } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import type { DbConversationSummary, FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  resetDraftAccountsForTest,
  setDraftAccount,
  useDraftAccountsStore,
} from "@/stores/draft-accounts-store"

import {
  accountHoldOf,
  ComposerAccountChip,
  ComposerAccountHoldLine,
  connectionOnOtherAccount,
  draftAccountOf,
  useComposerAccount,
  type ComposerAccount,
  type UseComposerAccountOptions,
} from "./composer-account"

vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(() => Promise.resolve(() => {})),
  onTransportReconnect: () => null,
}))

const CLAUDE: InstanceSummary = { id: "claude_code", name: "", enabled: true }
const WORK: InstanceSummary = {
  id: "claude_code@work",
  name: "Work",
  color: "#2563eb",
  enabled: true,
}
const OFF: InstanceSummary = { id: "claude_code@off", name: "Off" }
const CODEX: InstanceSummary = { id: "codex", name: "", enabled: true }

const listed = vi.mocked(listAgentInstances)
let held: ComposerAccount

function Surface(props: Partial<UseComposerAccountOptions>) {
  const { instances } = useAgentInstances()
  const composerAccount = useComposerAccount({
    contextKey: "tab-1",
    agentType: "claude_code",
    conversationId: null,
    loadedRow: null,
    runtimeConversationId: -1,
    folderId: null,
    locked: false,
    ...props,
  })
  useEffect(() => {
    held = composerAccount
  })
  return (
    <>
      {instances === null ? null : <span data-testid="loaded" />}
      {composerAccount.hold ? (
        <ComposerAccountHoldLine hold={composerAccount.hold} />
      ) : null}
      {composerAccount.picker ? (
        <ComposerAccountChip
          agentType={props.agentType ?? "claude_code"}
          account={composerAccount.picker}
        />
      ) : null}
    </>
  )
}

function wrap(node: ReactNode) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {node}
    </NextIntlClientProvider>
  )
}

const loaded = () => screen.findByTestId("loaded")
const chip = () => screen.queryByRole("combobox", { name: /^Account: / })

beforeEach(async () => {
  resetDraftAccountsForTest()
  resetConversationRuntimeStore()
  useAppWorkspaceStore.setState({ allFolders: [], conversations: [] })
  listed.mockResolvedValue([CLAUDE, WORK, OFF, CODEX])
  await refreshAgentInstances()
})
afterEach(() => cleanup())

describe("draftAccountOf", () => {
  it("is the pick, else the folder's default, else the agent's default", () => {
    const work = "claude_code@work"
    expect(draftAccountOf("claude_code", work, null)).toBe(work)
    expect(draftAccountOf("claude_code", null, work)).toBe(work)
    expect(draftAccountOf("claude_code", "claude_code", work)).toBe(
      "claude_code"
    )
    expect(draftAccountOf("claude_code", null, null)).toBe("claude_code")
  })

  it("passes over one of another agent", () => {
    expect(draftAccountOf("codex", "claude_code@work", null)).toBe("codex")
    expect(draftAccountOf("codex", "claude_code@work", "codex@home")).toBe(
      "codex@home"
    )
  })
})

describe("accountHoldOf", () => {
  const all = [CLAUDE, WORK, OFF, CODEX]
  it.each([
    ["claude_code@work", null],
    ["claude_code@off", "off"],
    ["claude_code@gone", "removed"],
    ["claude_code", null],
  ])("%s: %s", (account, hold) => {
    expect(accountHoldOf("claude_code", account, all)).toBe(hold)
  })

  it("holds nothing before the accounts are read", () => {
    expect(accountHoldOf("claude_code", "claude_code@gone", null)).toBeNull()
  })

  it("takes one deleted but still listed for removed", () => {
    const deleted = { ...WORK, removed_at: "2026-12-24T10:00:00Z" }
    expect(accountHoldOf("claude_code", WORK.id, [CLAUDE, deleted])).toBe(
      "removed"
    )
  })
})

describe("a draft's account", () => {
  it("shows no chip while the agent has a single account", async () => {
    render(wrap(<Surface agentType="codex" />))
    await loaded()
    expect(chip()).toBeNull()
    expect(document.querySelector("[data-slot='composer-account']")).toBeNull()
    expect(held.agentInstance).toBeUndefined()
  })

  it.each([
    ["on the desktop", (node: ReactNode) => node],
    [
      "on the phone",
      (node: ReactNode) => <MobileUiProvider>{node}</MobileUiProvider>,
    ],
  ])("is picked from the chip %s", async (_where, around) => {
    const user = userEvent.setup()
    render(wrap(around(<Surface />)))
    await loaded()
    expect(chip()).toHaveAccessibleName("Account: Claude Code")
    await user.click(chip()!)
    // One turned off isn't offered.
    expect(screen.queryByRole("option", { name: /Off/ })).toBeNull()
    await user.click(await screen.findByRole("option", { name: "Work" }))
    expect(chip()).toHaveAccessibleName("Account: Work")
    expect(held.agentInstance).toBe("claude_code@work")
  })

  it("starts on its folder's default account", async () => {
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 7, default_agent_instance: "claude_code@work" },
      ] as unknown as FolderDetail[],
    })
    render(wrap(<Surface folderId={7} />))
    await loaded()
    expect(held.account).toBe("claude_code@work")
  })

  it("stays the one picked when it is removed, until another is picked", async () => {
    const user = userEvent.setup()
    setDraftAccount("tab-1", "claude_code@work")
    render(wrap(<Surface />))
    await loaded()
    expect(held.hold).toBeNull()

    listed.mockResolvedValue([CLAUDE, CODEX])
    await act(() => refreshAgentInstances())
    expect(held.account).toBe("claude_code@work")
    expect(held.hold).toBe("removed")
    expect(chip()).toHaveAccessibleName("Account: Removed account")
    expect(screen.getByRole("status")).toHaveTextContent(/was removed/)

    await user.click(chip()!)
    await user.click(await screen.findByRole("option", { name: /Claude Code/ }))
    expect(held.account).toBe("claude_code")
    expect(held.hold).toBeNull()
    expect(screen.queryByRole("status")).toBeNull()
  })

  it("stays the one picked when it is turned off, and says so", async () => {
    setDraftAccount("tab-1", "claude_code@off")
    render(
      wrap(
        <MobileUiProvider>
          <Surface />
        </MobileUiProvider>
      )
    )
    await loaded()
    expect(held.account).toBe("claude_code@off")
    expect(held.hold).toBe("off")
    expect(chip()).toHaveAccessibleName("Account: Off, Off")
    expect(screen.getByRole("status")).toHaveTextContent(/is turned off/)
  })

  it("holds a folder's default account that is gone the same way", async () => {
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 7, default_agent_instance: "claude_code@gone" },
      ] as unknown as FolderDetail[],
    })
    render(wrap(<Surface folderId={7} />))
    await loaded()
    expect(held.account).toBe("claude_code@gone")
    expect(held.hold).toBe("removed")
  })

  it("can't be changed once its first message is on its way", async () => {
    setDraftAccount("tab-1", "claude_code@work")
    render(wrap(<Surface locked />))
    await loaded()
    expect(chip()).toBeNull()
    expect(
      screen.getByRole("img", { name: "Account: Work" })
    ).toBeInTheDocument()
  })
})

describe("a conversation's account", () => {
  const row = (agent_instance?: string) =>
    ({ id: 5, agent_instance }) as unknown as DbConversationSummary

  it("is the one its row names, shown but not changeable", async () => {
    useAppWorkspaceStore.setState({ conversations: [row("claude_code@work")] })
    render(wrap(<Surface conversationId={5} runtimeConversationId={5} />))
    await loaded()
    expect(held.account).toBe("claude_code@work")
    expect(held.picker?.locked).toBe(true)
    expect(
      screen.getByRole("img", { name: "Account: Work" })
    ).toBeInTheDocument()
  })

  it("is the default account for a row that names none, whatever was picked", async () => {
    setDraftAccount("tab-1", "claude_code@work")
    render(
      wrap(
        <Surface
          conversationId={5}
          runtimeConversationId={5}
          loadedRow={row()}
        />
      )
    )
    await loaded()
    expect(held.account).toBe("claude_code")
  })

  it("keeps the draft's until the new row is read", async () => {
    setDraftAccount("tab-1", "claude_code@work")
    render(wrap(<Surface conversationId={5} runtimeConversationId={-1} />))
    await loaded()
    expect(held.account).toBe("claude_code@work")
  })

  it("follows the live session, which knows of a move before the row", async () => {
    useAppWorkspaceStore.setState({ conversations: [row()] })
    render(wrap(<Surface conversationId={5} runtimeConversationId={5} />))
    await loaded()
    expect(held.account).toBe("claude_code")
    act(() => {
      useConversationRuntimeStore.getState().actions.setTranscript(
        5,
        transcriptFromSnapshot(
          {
            seq: 1,
            session: { instance: "claude_code@work" } as SessionView,
          },
          "conn-1"
        )
      )
    })
    expect(held.account).toBe("claude_code@work")
  })
})

describe("a draft's pick", () => {
  const picks = () => useDraftAccountsStore.getState().picks
  const row = { id: 5, agent_instance: "claude_code@work" }

  it("goes once the new conversation's row is read, not before", async () => {
    setDraftAccount("tab-1", "claude_code@work")
    setDraftAccount("tab-2", "codex")
    render(wrap(<Surface conversationId={5} />))
    await loaded()
    expect(picks()).toHaveProperty("tab-1")
    expect(held.known).toBe(true)
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [row] as unknown as DbConversationSummary[],
      })
    )
    expect(picks()).toEqual({ "tab-2": "codex" })
    expect(held.account).toBe("claude_code@work")
  })

  it("goes with a closed draft, and outlives a remount of an open one", async () => {
    let open = true
    const isDraftOpen = () => open
    setDraftAccount("tab-1", "claude_code@work")
    const first = render(wrap(<Surface isDraftOpen={isDraftOpen} />))
    await loaded()
    first.unmount()
    expect(picks()).toEqual({ "tab-1": "claude_code@work" })
    const second = render(wrap(<Surface isDraftOpen={isDraftOpen} />))
    await loaded()
    expect(held.account).toBe("claude_code@work")
    open = false
    second.unmount()
    expect(picks()).toEqual({})
  })
})

it("doesn't call an unread conversation's account known", async () => {
  const { rerender } = render(wrap(<Surface conversationId={5} />))
  await loaded()
  expect(held.known).toBe(false)
  // No chip rather than the default account's.
  expect(held.picker).toBeUndefined()
  expect(document.querySelector("[data-slot='composer-account']")).toBeNull()
  // Read, a row that names none is on the default account.
  rerender(
    wrap(
      <Surface
        conversationId={5}
        loadedRow={{ id: 5 } as unknown as DbConversationSummary}
      />
    )
  )
  expect(held.known).toBe(true)
  expect(held.account).toBe("claude_code")
  expect(
    screen.getByRole("img", { name: "Account: Claude Code" })
  ).toBeInTheDocument()
})

describe("connectionOnOtherAccount", () => {
  it("is a live connection on an account other than the draft's", () => {
    const conn = { connectionId: "c", agentType: "codex" }
    expect(connectionOnOtherAccount(conn, "codex")).toBe(false)
    expect(connectionOnOtherAccount(conn, "codex@work")).toBe(true)
    expect(
      connectionOnOtherAccount(
        { ...conn, agentInstance: "codex@work" },
        "codex@work"
      )
    ).toBe(false)
    expect(
      connectionOnOtherAccount(
        { connectionId: null, agentType: null },
        "codex@work"
      )
    ).toBe(false)
  })
})
