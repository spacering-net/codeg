import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  refreshAgentInstances,
  resetAgentInstancesForTest,
} from "@/components/agents/instance-picker/use-agent-instances"
import {
  fixtureTranscript,
  runtimeSession,
  seedRuntimeSessions,
} from "@/components/message/__fixtures__/runtime-session"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import enMessages from "@/i18n/messages/en.json"
import {
  parseMovePlan,
  type MoveOutcome,
  type MovePlan,
} from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import {
  conversationStaysOnAccount,
  getConversationMoveFacts,
  setConversationStayOnAccount,
  switchConversationInstance,
} from "@/lib/api/conversation-move"
import type { ConversationKind, FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime/store"
import { resetTabStore, useTabStore } from "@/stores/tab-store"

import {
  account,
  contractFixture,
  trustRequestFixture,
} from "./__fixtures__/agent-contract"
import {
  MoveDialog,
  MoveToAccountMenuItem,
  type AccountMovable,
} from "./move-dialog"

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))
vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/api/conversation-move", () => ({
  conversationStaysOnAccount: vi.fn(),
  getConversationMoveFacts: vi.fn(),
  setConversationStayOnAccount: vi.fn(),
  switchConversationInstance: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

const CONVERSATION: AccountMovable = {
  id: 812,
  title: "Fix the flaky test",
  agent_type: "claude_code",
  kind: "regular",
  agent_instance: "claude_code@work",
  folder_id: 3,
  status: "completed",
  git_branch: null,
}
const SAME: MovePlan = { type: "refuse", reason: { type: "same_instance" } }
const RUNNING: MovePlan = {
  type: "refuse",
  reason: { type: "ineligible", reason: { type: "turn_running" } },
}
const HANDOFF = parseMovePlan(contractFixture("move_plan.fresh_with_handoff"))
const BACKGROUND = parseMovePlan(contractFixture("move_plan.refuse"))
const MOVED = contractFixture("move_outcome.relay") as MoveOutcome

/** What moving to each account answers. */
let plans: Record<string, MovePlan>

const switched = vi.mocked(switchConversationInstance)
const facts = vi.mocked(getConversationMoveFacts)
const stays = vi.mocked(conversationStaysOnAccount)
const setStay = vi.mocked(setConversationStayOnAccount)

function renderEn(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

function openDialog(over: Partial<AccountMovable> = {}) {
  const onClose = vi.fn()
  renderEn(
    <MoveDialog conversation={{ ...CONVERSATION, ...over }} onClose={onClose} />
  )
  return onClose
}

const option = (name: string) => screen.findByRole("radio", { name })
const moveButton = (name = "Move") => screen.getByRole("button", { name })

beforeEach(() => {
  plans = {
    claude_code: { type: "transplant" },
    "claude_code@work": SAME,
    "claude_code@backup": { type: "resume_in_group" },
  }
  resetConversationRuntimeStore()
  resetAgentInstancesForTest()
  vi.mocked(listAgentInstances).mockResolvedValue([
    account("claude_code", "Claude Code"),
    account("claude_code@work", "Work"),
    account("claude_code@backup", "Backup"),
  ])
  facts.mockReset()
  facts.mockImplementation(async (_conversation, instance) => ({
    facts: {},
    plan: plans[instance],
  }))
  switched.mockReset()
  stays.mockReset()
  stays.mockResolvedValue(false)
  setStay.mockReset()
  setStay.mockResolvedValue(undefined)
  vi.mocked(toast.success).mockClear()
})
afterEach(cleanup)

describe("MoveDialog", () => {
  it("lists the other accounts with what goes along, and moves to the one picked", async () => {
    switched.mockResolvedValue({
      method: "resume_in_group",
      withdrawn_requests: 0,
    })
    const onClose = openDialog()
    expect(await screen.findByText("Now on Work.")).toBeInTheDocument()
    expect(
      await screen.findByText("The whole history goes along, as a copy.")
    ).toBeInTheDocument()
    expect(
      screen.getByText("The whole history goes along.")
    ).toBeInTheDocument()
    expect(screen.queryByRole("radio", { name: "Work" })).toBeNull()

    await userEvent.click(await option("Backup"))
    await userEvent.click(moveButton())
    expect(switched).toHaveBeenCalledWith({
      conversation_id: 812,
      instance_id: "claude_code@backup",
      action: { type: "move" },
    })
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(toast.success).toHaveBeenCalledWith(
      "The conversation is on Backup now",
      undefined
    )
  })

  it("says why a new session with a summary is started instead", async () => {
    plans["claude_code@backup"] = HANDOFF
    openDialog()
    expect(
      await screen.findByText(
        "Starts a new session with a summary of this conversation: this account uses another provider."
      )
    ).toBeInTheDocument()
  })

  it("says in words why an account can't take it, and picks one that can", async () => {
    plans["claude_code"] = {
      type: "refuse",
      reason: { type: "target_not_ready" },
    }
    openDialog()
    expect(
      await screen.findByText(/^This account isn't ready yet/)
    ).toBeInTheDocument()
    expect(await option("Claude Code")).toBeDisabled()
    await waitFor(async () => expect(await option("Backup")).toBeChecked())
    expect(document.body.textContent).not.toContain("target_not_ready")
  })

  it("says once what holds for every account, and checks again", async () => {
    plans = {
      claude_code: RUNNING,
      "claude_code@work": RUNNING,
      "claude_code@backup": RUNNING,
    }
    openDialog()
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The agent is still working. Stop it or let it finish first."
    )
    // Which account it is on comes from its row then.
    expect(screen.getByText("Now on Work.")).toBeInTheDocument()
    expect(moveButton()).toBeDisabled()

    plans = {
      claude_code: { type: "transplant" },
      "claude_code@work": SAME,
      "claude_code@backup": { type: "resume_in_group" },
    }
    await userEvent.click(moveButton("Check again"))
    await waitFor(() => expect(moveButton()).toBeEnabled())
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("asks before stopping background work, and tells what it stopped", async () => {
    plans = {
      claude_code: BACKGROUND,
      "claude_code@work": BACKGROUND,
      "claude_code@backup": BACKGROUND,
    }
    switched.mockResolvedValue(MOVED)
    openDialog()
    expect(
      await screen.findByText(
        "Work still running in the background is stopped: npm test -- --watch"
      )
    ).toBeInTheDocument()
    await userEvent.click(moveButton("Stop background work and move"))
    expect(switched).toHaveBeenCalledWith({
      conversation_id: 812,
      instance_id: "claude_code",
      action: { type: "move", stop_background_work: true },
    })
    await waitFor(() =>
      expect(toast.success).toHaveBeenCalledWith(
        "The conversation is on Claude Code now",
        { description: "Stopped: npm test -- --watch · 1 request withdrawn" }
      )
    )
  })

  it("keeps a refused move open with its reason", async () => {
    switched.mockRejectedValue(contractFixture("move_error.ineligible"))
    const onClose = openDialog()
    await waitFor(() => expect(moveButton()).toBeEnabled())
    await userEvent.click(moveButton())
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The agent is still working."
    )
    expect(onClose).not.toHaveBeenCalled()
  })

  it("keeps the account picked when it can't take the conversation any more", async () => {
    switched.mockImplementation(async () => {
      plans["claude_code@backup"] = {
        type: "refuse",
        reason: { type: "target_not_ready" },
      }
      throw { type: "refused", reason: { type: "target_not_ready" } }
    })
    openDialog()
    await waitFor(async () => expect(await option("Backup")).toBeEnabled())
    await userEvent.click(await option("Backup"))
    await userEvent.click(moveButton())
    expect(
      await screen.findByText(
        "Backup can't take this conversation any more. Pick another account."
      )
    ).toBeInTheDocument()
    expect(await option("Backup")).toBeChecked()
    expect(await option("Backup")).toBeDisabled()
    // Another account could go, but it isn't the one chosen.
    expect(await option("Claude Code")).toBeEnabled()
    expect(moveButton()).toBeDisabled()

    switched.mockResolvedValue(MOVED)
    await userEvent.click(await option("Claude Code"))
    expect(screen.queryByText(/Pick another account/)).toBeNull()
    await userEvent.click(moveButton())
    expect(switched.mock.calls.map(([req]) => req.instance_id)).toEqual([
      "claude_code@backup",
      "claude_code",
    ])
  })

  it("keeps the row of a picked account that was removed", async () => {
    openDialog()
    await waitFor(async () => expect(await option("Backup")).toBeEnabled())
    await userEvent.click(await option("Backup"))
    vi.mocked(listAgentInstances).mockResolvedValue([
      account("claude_code", "Claude Code"),
      account("claude_code@work", "Work"),
    ])
    await act(() => refreshAgentInstances())
    expect(
      await screen.findByText("This account is no longer available.")
    ).toBeInTheDocument()
    expect(await option("Backup")).toBeChecked()
    await waitFor(async () => expect(await option("Claude Code")).toBeEnabled())
    expect(moveButton()).toBeDisabled()
    expect(switched).not.toHaveBeenCalled()
  })

  describe("whose account was removed", () => {
    const copy = enMessages.Folder.chat.composerNotices

    beforeEach(() => {
      resetTabStore()
      useAppWorkspaceStore.setState({
        allFolders: [
          { id: 3, name: "repo", path: "/repo", kind: "regular" },
        ] as unknown as FolderDetail[],
      })
      vi.mocked(listAgentInstances).mockResolvedValue([
        account("claude_code", "Claude Code"),
        account("claude_code@backup", "Backup"),
      ])
      plans = { claude_code: HANDOFF, "claude_code@backup": HANDOFF }
    })

    it("offers a new conversation when no account can take it", async () => {
      const onClose = openDialog()
      const start = await screen.findByRole("button", {
        name: copy.continueInNew,
      })
      expect(screen.getByText(copy.accountStranded)).toBeInTheDocument()
      expect(screen.queryByRole("radio")).toBeNull()
      expect(screen.queryByRole("button", { name: "Move" })).toBeNull()

      await userEvent.click(start)
      expect(onClose).toHaveBeenCalledOnce()
      expect(switched).not.toHaveBeenCalled()
      expect(useTabStore.getState().rawTabs).toEqual([
        expect.objectContaining({
          conversationId: null,
          folderId: 3,
          agentType: "claude_code",
        }),
      ])
    })

    it("moves only to one that can take it as it is", async () => {
      plans["claude_code@backup"] = { type: "transplant" }
      openDialog()
      await waitFor(async () => expect(await option("Backup")).toBeEnabled())
      // The other needs a summary that nothing can write any more.
      await waitFor(() => expect(screen.getAllByRole("radio")).toHaveLength(1))
      expect(moveButton()).toBeInTheDocument()
      expect(
        screen.queryByRole("button", { name: copy.continueInNew })
      ).toBeNull()
    })
  })

  it("moves its preselection along while nothing was picked", async () => {
    openDialog()
    await waitFor(async () => expect(await option("Claude Code")).toBeChecked())
    vi.mocked(listAgentInstances).mockResolvedValue([
      account("claude_code", "Claude Code"),
      account("claude_code@work", "Work"),
      account("claude_code@backup", "Backup"),
      account("claude_code@new", "New"),
    ])
    plans["claude_code"] = {
      type: "refuse",
      reason: { type: "target_not_ready" },
    }
    plans["claude_code@new"] = { type: "transplant" }
    await act(() => refreshAgentInstances())
    await waitFor(async () => expect(await option("Backup")).toBeChecked())
    await waitFor(() => expect(moveButton()).toBeEnabled())
    expect(screen.queryByText(/Pick another account/)).toBeNull()
  })

  it("stays with the conversation it was opened for", async () => {
    switched.mockResolvedValue(MOVED)
    const dialog = (conversation: AccountMovable) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MoveDialog conversation={conversation} onClose={vi.fn()} />
      </NextIntlClientProvider>
    )
    const { rerender } = render(dialog(CONVERSATION))
    rerender(dialog({ ...CONVERSATION, id: 900, title: "Another one" }))
    expect(screen.getByText(/Fix the flaky test/)).toBeInTheDocument()
    await waitFor(() => expect(moveButton()).toBeEnabled())
    await userEvent.click(moveButton())
    expect(switched.mock.calls[0]![0].conversation_id).toBe(812)
    expect(facts.mock.calls.every(([id]) => id === 812)).toBe(true)
  })

  it("believes the session over the row, and reads its transcript again once moved", async () => {
    const loadTranscript = vi.fn(async () => {})
    const { actions } = useConversationRuntimeStore.getState()
    useConversationRuntimeStore.setState({
      actions: { ...actions, loadTranscript },
    })
    try {
      // Opened as a draft: its session keeps the draft's key.
      const transcript = fixtureTranscript(
        [],
        [],
        [{ ...trustRequestFixture("hooks"), outlives_turn: true }]
      )
      seedRuntimeSessions(
        runtimeSession(-7, {
          dbConversationId: 812,
          transcript: { ...transcript, session: { instance: "claude_code" } },
        })
      )
      plans = {
        claude_code: SAME,
        "claude_code@work": { type: "transplant" },
        "claude_code@backup": { type: "transplant" },
      }
      switched.mockResolvedValue(MOVED)
      openDialog()
      expect(await screen.findByText("Now on Claude Code.")).toBeInTheDocument()
      expect(
        screen.getByText("Moving withdraws 1 request that is still open.")
      ).toBeInTheDocument()
      await waitFor(() => expect(moveButton()).toBeEnabled())
      await userEvent.click(moveButton())
      await waitFor(() => expect(loadTranscript).toHaveBeenCalledWith(-7))
    } finally {
      useConversationRuntimeStore.setState({ actions })
    }
  })

  it("shows that the conversation stays on its account, and undoes it", async () => {
    stays.mockResolvedValue(true)
    const onClose = openDialog()
    const toggle = screen.getByRole("switch", { name: "Stay on this account" })
    await waitFor(() => expect(toggle).toBeChecked())
    expect(stays).toHaveBeenCalledWith(812)
    expect(
      await screen.findByText(/^When Work reaches its usage limit/)
    ).toBeInTheDocument()

    await userEvent.click(toggle)
    expect(setStay).toHaveBeenCalledExactlyOnceWith(812, false)
    expect(toggle).not.toBeChecked()
    // The dialog is still there to move it, too.
    expect(onClose).not.toHaveBeenCalled()
    await waitFor(() => expect(moveButton()).toBeEnabled())
  })

  it("puts the switch back when staying couldn't be saved", async () => {
    setStay.mockRejectedValue(new Error("the disk is full"))
    openDialog()
    const toggle = screen.getByRole("switch", { name: "Stay on this account" })
    await waitFor(() => expect(toggle).toBeEnabled())
    await userEvent.click(toggle)
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't read or change this setting: the disk is full"
    )
    expect(toggle).not.toBeChecked()
  })

  it("says a new session waits for the next message", async () => {
    plans["claude_code"] = HANDOFF
    switched.mockResolvedValue(
      contractFixture("move_outcome.pending_handoff") as MoveOutcome
    )
    openDialog()
    await waitFor(() => expect(moveButton()).toBeEnabled())
    await userEvent.click(await option("Claude Code"))
    await userEvent.click(moveButton())
    await waitFor(() =>
      expect(toast.success).toHaveBeenCalledWith(
        "Your next message continues on Claude Code",
        undefined
      )
    )
  })
})

describe("MoveToAccountMenuItem", () => {
  async function openMenu(kind: ConversationKind) {
    const onSelect = vi.fn()
    renderEn(
      <DropdownMenu defaultOpen>
        <DropdownMenuTrigger>menu</DropdownMenuTrigger>
        <DropdownMenuContent>
          <MoveToAccountMenuItem
            variant="dropdown"
            conversation={{ ...CONVERSATION, kind }}
            onSelect={onSelect}
          />
        </DropdownMenuContent>
      </DropdownMenu>
    )
    await waitFor(() => expect(listAgentInstances).toHaveBeenCalled())
    await act(async () => {})
    return onSelect
  }
  const entry = () =>
    screen.queryByRole("menuitem", { name: "Move to account…" })

  it("is there with two accounts, and checks none of them yet", async () => {
    const onSelect = await openMenu("regular")
    await userEvent.click(entry()!)
    expect(onSelect).toHaveBeenCalled()
    expect(facts).not.toHaveBeenCalled()
  })

  it.each(["delegate", "loop", "personal"] as const)(
    "isn't there for a %s conversation",
    async (kind) => {
      await openMenu(kind)
      expect(entry()).toBeNull()
    }
  )

  it("isn't there with one account", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([
      account("claude_code", "Claude Code"),
      account("codex@work", "Codex work"),
    ])
    renderEn(
      <DropdownMenu defaultOpen>
        <DropdownMenuTrigger>menu</DropdownMenuTrigger>
        <DropdownMenuContent>
          <MoveToAccountMenuItem
            variant="dropdown"
            conversation={{ ...CONVERSATION, agent_instance: undefined }}
            onSelect={vi.fn()}
          />
        </DropdownMenuContent>
      </DropdownMenu>
    )
    await waitFor(() => expect(listAgentInstances).toHaveBeenCalled())
    await act(async () => {})
    expect(entry()).toBeNull()
  })
})
