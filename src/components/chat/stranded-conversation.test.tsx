import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  refreshAgentInstances,
  resetAgentInstancesForTest,
} from "@/components/agents/instance-picker/use-agent-instances"
import enMessages from "@/i18n/messages/en.json"
import type { MovePlan, ReadinessSnapshot } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import { getConversationMoveFacts } from "@/lib/api/conversation-move"
import {
  buildNewConversationDraftStorageKey,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"
import type { DbConversationSummary, FolderDetail } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  resetDraftAccountsForTest,
  useDraftAccountsStore,
} from "@/stores/draft-accounts-store"
import { resetTabStore, useTabStore } from "@/stores/tab-store"

import { account } from "./__fixtures__/agent-contract"
import { StrandedConversationNotice } from "./stranded-conversation"

const readiness = vi.hoisted(() => ({
  listeners: new Set<(snapshot: ReadinessSnapshot) => void>(),
}))
vi.mock("@/lib/api/agent-readiness", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/agent-readiness")>()),
  subscribeAgentReadiness: (
    listener: (snapshot: ReadinessSnapshot) => void
  ) => {
    readiness.listeners.add(listener)
    return () => readiness.listeners.delete(listener)
  },
}))
vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/api/conversation-move", () => ({
  getConversationMoveFacts: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

const copy = enMessages.Folder.chat.composerNotices
const HANDOFF: MovePlan = {
  type: "fresh_with_handoff",
  why: "history_unreadable",
}
const NOT_READY: MovePlan = {
  type: "refuse",
  reason: { type: "target_not_ready" },
}

const ROW: DbConversationSummary = {
  id: 812,
  folder_id: 3,
  title: "Fix the flaky test",
  title_locked: false,
  agent_type: "claude_code",
  agent_instance: "claude_code@gone",
  status: "completed",
  kind: "regular",
  model: null,
  git_branch: null,
  external_id: null,
  message_count: 4,
  child_count: 0,
  created_at: "2026-12-20T00:00:00Z",
  updated_at: "2026-12-20T00:00:00Z",
  pinned_at: null,
}

/** What moving to each account answers. */
let plans: Record<string, MovePlan>
const facts = vi.mocked(getConversationMoveFacts)

function setFolder(defaultInstance: string | null) {
  const folder = {
    id: 3,
    name: "repo",
    path: "/repo",
    kind: "regular",
    default_agent_type: null,
    default_agent_instance: defaultInstance,
  } as unknown as FolderDetail
  useAppWorkspaceStore.setState({ folders: [folder], allFolders: [folder] })
}

function renderNotice(over: Partial<DbConversationSummary> = {}) {
  const row = { ...ROW, ...over }
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StrandedConversationNotice
        conversationId={row.id}
        loadedRow={row}
        account={row.agent_instance ?? row.agent_type}
      />
    </NextIntlClientProvider>
  )
}

const offer = () => screen.queryByRole("button", { name: copy.continueInNew })

/** Every account's answer is in. */
async function answered(times = 2) {
  await waitFor(() => expect(facts).toHaveBeenCalledTimes(times))
  await act(async () => {})
}

/** The draft the button opened, and what is written in it. */
function draftOpened() {
  const draft = useTabStore
    .getState()
    .rawTabs.find((tab) => tab.conversationId == null)
  if (!draft) throw new Error("no draft was opened")
  return {
    draft,
    saved: loadMessageInputDraftV2(
      buildNewConversationDraftStorageKey(draft.id)
    ),
  }
}

beforeEach(async () => {
  plans = { claude_code: HANDOFF, "claude_code@work": HANDOFF }
  readiness.listeners.clear()
  resetAppWorkspaceStore()
  resetTabStore()
  resetDraftAccountsForTest()
  resetAgentInstancesForTest()
  setFolder(null)
  vi.mocked(listAgentInstances).mockResolvedValue([
    account("claude_code", "Claude Code"),
    account("claude_code@work", "Work"),
  ])
  facts.mockReset()
  facts.mockImplementation(async (_conversation, instance) => ({
    facts: {},
    plan: plans[instance],
  }))
  await refreshAgentInstances()
})
afterEach(cleanup)

describe("a conversation whose account was removed", () => {
  it("a_stranded_conversation_offers_a_new_one", async () => {
    setFolder("claude_code@work")
    renderNotice()
    expect(offer()).toBeNull()
    await userEvent.click(
      await screen.findByRole("button", { name: copy.continueInNew })
    )
    expect(screen.getByText(copy.accountStranded)).toBeInTheDocument()

    const { draft } = draftOpened()
    expect(draft).toMatchObject({ folderId: 3, agentType: "claude_code" })
    expect(useTabStore.getState().activeTabId).toBe(draft.id)
    // The folder's own account, as it can be used.
    expect(useDraftAccountsStore.getState().picks[draft.id]).toBe(
      "claude_code@work"
    )
  })

  it("the_draft_references_the_old_conversation", async () => {
    renderNotice()
    const button = await screen.findByRole("button", {
      name: copy.continueInNew,
    })
    await userEvent.click(button)
    const { draft, saved } = draftOpened()
    expect(saved).toEqual({
      kind: "doc",
      doc: {
        type: "doc",
        content: [
          {
            type: "paragraph",
            content: [
              {
                type: "reference",
                attrs: expect.objectContaining({
                  refType: "session",
                  label: "Fix the flaky test",
                  uri: "codeg://session/812",
                }),
              },
              { type: "text", text: " " },
            ],
          },
        ],
      },
    })
    expect(useDraftAccountsStore.getState().picks[draft.id]).toBe("claude_code")

    // Again, with something written there since: that stays, and the
    // conversation is mentioned once.
    const mention = saved?.kind === "doc" ? (saved.doc.content ?? []) : []
    const note = [{ type: "text", text: "and run it twice" }]
    const written = {
      type: "doc",
      content: [...mention, { type: "paragraph", content: note }],
    }
    saveMessageInputDraftV2(
      buildNewConversationDraftStorageKey(draft.id),
      written
    )
    await userEvent.click(button)
    expect(draftOpened().draft.id).toBe(draft.id)
    expect(draftOpened().saved).toEqual({ kind: "doc", doc: written })
  })

  it.each<[string, MovePlan]>([
    ["a shared history", { type: "resume_in_group" }],
    ["a copy", { type: "transplant" }],
  ])(
    "a_resumable_conversation_does_not_offer_it: %s",
    async (_how, resumable) => {
      plans["claude_code@work"] = resumable
      renderNotice()
      await answered()
      expect(offer()).toBeNull()
      expect(screen.queryByText(copy.accountStranded)).toBeNull()
    }
  )

  it("asks nothing about a conversation whose account is there", async () => {
    renderNotice({ agent_instance: "claude_code@work" })
    await act(async () => {})
    expect(facts).not.toHaveBeenCalled()
    expect(offer()).toBeNull()
  })

  it("starts only on an account that can be used, and asks again as one can", async () => {
    plans = { claude_code: NOT_READY, "claude_code@work": NOT_READY }
    renderNotice()
    await answered()
    expect(offer()).toBeNull()

    plans["claude_code@work"] = HANDOFF
    act(() => {
      readiness.listeners.forEach((listener) =>
        listener({ instance: "claude_code@work" } as ReadinessSnapshot)
      )
    })
    await userEvent.click(
      await screen.findByRole("button", { name: copy.continueInNew })
    )
    const { draft } = draftOpened()
    expect(useDraftAccountsStore.getState().picks[draft.id]).toBe(
      "claude_code@work"
    )
  })
})
