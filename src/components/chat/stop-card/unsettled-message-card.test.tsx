import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  fixtureTranscript,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "@/components/message/__fixtures__/runtime-session"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationSource, Item } from "@/lib/agent-contract"
import {
  getConversationSource,
  settleAgentSwitch,
} from "@/lib/api/conversation-source"
import type { MessageTurn, PromptDraft } from "@/lib/types"
import {
  getRuntimeSession,
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { resetConversationSourcesForTest } from "@/stores/conversation-source-store"
import {
  addUnsentPrompt,
  noteSentPrompt,
  resetUnsentPrompts,
  selectSent,
  selectUnsent,
  useUnsentPromptsStore,
} from "@/stores/unsent-prompts-store"

import { UnsettledMessageCard } from "./unsettled-message-card"

vi.mock("@/lib/api/conversation-source", () => ({
  getAgentSwitchOptions: vi.fn(async () => ({ agents: [] })),
  getConversationSource: vi.fn(),
  settleAgentSwitch: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

const ROW = 5
const RUNTIME = -1
const OP = "op-1"
const draft: PromptDraft = {
  blocks: [{ type: "text", text: "fix it" }],
  displayText: "fix it",
}
const PICTURE = {
  type: "image",
  data: "iVBORw0KGgo=",
  mime_type: "image/png",
} as const
const settled = vi.mocked(settleAgentSwitch)
const onPutBack = vi.fn()

const on = (
  instance: string,
  more: Partial<ConversationSource> = {}
): ConversationSource => ({ conversation_id: ROW, instance, ...more })

const boundary = (id: string, from: string, to: string): Item => ({
  id,
  status: "completed",
  type: "segment_boundary",
  from_instance: from,
  to_instance: to,
  method: "resume_with_handoff",
  reason: "manual",
})
const message = (id: string, turnId: string, text: string, op: string) =>
  ({ ...userItem(id, turnId, text), op_id: op }) as Item

function hold(...items: Item[]) {
  seedRuntimeSessions(
    runtimeSession(RUNTIME, {
      dbConversationId: ROW,
      transcript: fixtureTranscript([], items),
    })
  )
}
/** The conversation went from Claude Code to Codex with the last message. */
const holdMessage = () =>
  hold(
    message("u1", "t1", "hello", "op-0"),
    boundary("b1", "claude_code", "codex"),
    message("u2", "t2", "fix it", OP)
  )
const held = () =>
  (getRuntimeSession(RUNTIME)?.transcript?.items ?? []).map(({ id }) => id)

type Around = (card: ReactNode) => ReactNode
const SURFACES: [string, Around][] = [
  ["on the desktop", (card) => card],
  ["on the phone", (card) => <MobileUiProvider>{card}</MobileUiProvider>],
]

async function show(around: Around = (card) => card) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {around(
        <UnsettledMessageCard
          conversationId={ROW}
          runtimeConversationId={RUNTIME}
          agentType="claude_code"
          onPutBack={onPutBack}
        />
      )}
    </NextIntlClientProvider>
  )
  await act(async () => {})
}
const card = () => document.querySelector("[data-slot='unsettled-message']")
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }))
  })

beforeEach(() => {
  onPutBack.mockReset()
  resetUnsentPrompts()
  resetConversationRuntimeStore()
  resetConversationSourcesForTest()
  localStorage.clear()
  vi.mocked(getConversationSource).mockResolvedValue(
    on("codex", { unsettled: "codex" })
  )
  settled
    .mockReset()
    .mockImplementation(async (_id, goesOn) =>
      goesOn
        ? { source: on("codex") }
        : { source: on("claude_code"), message: { id: OP, text: "fix it" } }
    )
})
afterEach(cleanup)

it("is nothing over a conversation whose messages arrived", async () => {
  vi.mocked(getConversationSource).mockResolvedValue(on("codex"))
  await show()
  expect(card()).toBeNull()
})

it.each(SURFACES)("asks where it goes on, %s", async (_where, around) => {
  await show(around)
  expect(
    screen.getByText("No word on whether Codex got this message")
  ).toBeVisible()
  expect(
    screen.getByText(/^With Codex, .* Back with Claude Code,/)
  ).toBeVisible()
  expect(
    screen.getAllByRole("button").map((button) => button.textContent)
  ).toEqual(["Keep using Codex", "Back to Claude Code"])
})

describe("keeping the new agent", () => {
  it("leaves the message where it is", async () => {
    holdMessage()
    await show()
    await press("Keep using Codex")
    expect(settled).toHaveBeenCalledExactlyOnceWith(ROW, true)
    expect(card()).toBeNull()
    expect(held()).toEqual(["u1", "b1", "u2"])
    expect(onPutBack).not.toHaveBeenCalled()
  })
})

describe("going back to the agent before", () => {
  it("puts the message into the box, out of the conversation", async () => {
    holdMessage()
    await show()
    await press("Back to Claude Code")
    expect(settled).toHaveBeenCalledExactlyOnceWith(ROW, false)
    expect(card()).toBeNull()
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(draft.blocks)
    expect(held()).not.toContain("u2")
    expect(held()).toContain("u1")
  })

  it("takes the very one, with what was attached to it", async () => {
    const content = [...draft.blocks, PICTURE]
    hold(
      boundary("b1", "claude_code", "codex"),
      message("u1", "t1", "typed before it", "op-0"),
      { ...message("u2", "t2", "fix it", OP), content } as Item,
      message("u3", "t3", "typed after it", "op-2")
    )
    const other = { opId: "op-2", draft, modeId: null }
    noteSentPrompt(ROW, { ...other, afterTurn: null })
    const listed = { ...other, opId: "op-3", reason: null }
    addUnsentPrompt(ROW, { ...listed, delivery: "unconfirmed" })
    await show()
    await press("Back to Claude Code")
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(content)
    expect(held()).not.toContain("u2")
    expect(held()).toEqual(expect.arrayContaining(["u1", "u3"]))
    const prompts = useUnsentPromptsStore.getState()
    expect(selectSent(prompts, ROW).map(({ opId }) => opId)).toEqual(["op-2"])
    expect(selectUnsent(prompts, ROW).map(({ opId }) => opId)).toEqual(["op-3"])
  })

  it("takes one that is still on its way from here", async () => {
    hold(message("u1", "t1", "hello", "op-0"))
    const turn: MessageTurn = {
      id: OP,
      role: "user",
      blocks: [{ type: "text", text: "fix it" }],
      timestamp: "2026-12-28T10:00:00Z",
    }
    const { appendOptimisticTurn } =
      useConversationRuntimeStore.getState().actions
    appendOptimisticTurn(RUNTIME, turn, OP)
    noteSentPrompt(ROW, { opId: OP, draft, modeId: null, afterTurn: "t1" })
    await show()
    await press("Back to Claude Code")
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(draft.blocks)
    expect(getRuntimeSession(RUNTIME)?.optimisticTurns).toEqual([])
    expect(selectSent(useUnsentPromptsStore.getState(), ROW)).toEqual([])
  })

  it("takes one that is listed as maybe not arrived", async () => {
    const listed = { draft, modeId: null, reason: null }
    addUnsentPrompt(ROW, { ...listed, opId: "op-0", delivery: "not_sent" })
    addUnsentPrompt(ROW, { ...listed, opId: OP, delivery: "unconfirmed" })
    await show()
    await press("Back to Claude Code")
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(draft.blocks)
    const left = selectUnsent(useUnsentPromptsStore.getState(), ROW)
    expect(left.map(({ opId }) => opId)).toEqual(["op-0"])
  })

  it("has its words from the answer when the page hasn't the message", async () => {
    hold(
      boundary("b1", "claude_code", "codex"),
      message("u1", "t1", "another one", "op-0")
    )
    await show()
    await press("Back to Claude Code")
    expect(card()).toBeNull()
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(draft.blocks)
    expect(held()).toEqual(["b1", "u1"])
  })

  it.each(["claude_code", "codex"])(
    "puts nothing there when another device was first, on %s",
    async (instance) => {
      holdMessage()
      settled.mockResolvedValue({ source: on(instance), message: null })
      await show()
      await press("Back to Claude Code")
      expect(card()).toBeNull()
      expect(onPutBack).not.toHaveBeenCalled()
      expect(held()).toContain("u2")
    }
  )
})

it("says what it is doing, and asks again with why it didn't work", async () => {
  holdMessage()
  let fail: (error: Error) => void = () => {}
  settled.mockReturnValue(
    new Promise((_resolve, reject) => {
      fail = reject
    })
  )
  await show()
  await press("Back to Claude Code")
  expect(screen.getByText("Switching to Claude Code…")).toBeVisible()
  expect(screen.queryByRole("button")).toBeNull()

  await act(async () => fail(new Error("No route")))
  expect(screen.getByRole("alert")).toHaveTextContent("No route")
  expect(screen.getAllByRole("button")).toHaveLength(2)
  expect(onPutBack).not.toHaveBeenCalled()
  expect(held()).toContain("u2")
})
