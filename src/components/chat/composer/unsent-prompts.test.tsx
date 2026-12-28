import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { TranscriptSnapshot } from "@/lib/agent-contract"
import type { MessageTurn, PromptDraft } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  addUnsentPrompt,
  removeUnsentPrompt,
  resetUnsentPrompts,
  selectQueued,
  selectSent,
  selectUnsent,
  useUnsentPromptsStore,
} from "@/stores/unsent-prompts-store"

import {
  trackPromptSend,
  UnsentPromptList,
  useUnsentPrompts,
} from "./unsent-prompts"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

// Which skills there are to call is told in `use-message-queue.test.ts`.
vi.mock("@/hooks/use-agent-skills", () => ({
  knownAgentSkills: () => [],
  useAgentSkills: () => [],
}))

const ROW = 5
const RUNTIME = -1
const OP = "op-1"
const draft: PromptDraft = {
  blocks: [{ type: "text", text: "fix it" }],
  displayText: "fix it",
}
const onSend = vi.fn()
const onPutBack = vi.fn()

const runtime = () => useConversationRuntimeStore.getState()
const optimistic = () =>
  runtime().byConversationId.get(RUNTIME)?.optimisticTurns ?? []
const unsent = () => selectUnsent(useUnsentPromptsStore.getState(), ROW)

function Surface({ canSend = true }: { canSend?: boolean }) {
  const prompts = useUnsentPrompts(ROW, RUNTIME)
  return (
    <UnsentPromptList
      owner={ROW}
      prompts={prompts}
      canSend={canSend}
      onSend={onSend}
      onPutBack={onPutBack}
    />
  )
}

function wrap(node: ReactNode) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {node}
    </NextIntlClientProvider>
  )
}

function show(snapshot: Partial<TranscriptSnapshot>) {
  act(() => {
    runtime().actions.setTranscript(
      RUNTIME,
      transcriptFromSnapshot({ seq: 1, session: {}, ...snapshot }, "conn-1")
    )
  })
}

/** Puts the message in the conversation, as a surface does before a send. */
function track() {
  const turn: MessageTurn = {
    id: OP,
    role: "user",
    blocks: [{ type: "text", text: "fix it" }],
    timestamp: "2026-12-24T10:00:00Z",
  }
  act(() => runtime().actions.appendOptimisticTurn(RUNTIME, turn, OP))
  return trackPromptSend(
    { conversationId: ROW, runtimeConversationId: RUNTIME },
    { opId: OP, draft, modeId: "plan" }
  )
}

const FAILED_TURN = {
  turn_id: "t1",
  attempt: 1,
  stop_reason: "error",
  failure: { class: "transport", message: "the agent went away" },
} as const

beforeEach(() => {
  onSend.mockReset()
  onPutBack.mockReset()
  resetUnsentPrompts()
  resetConversationRuntimeStore()
  localStorage.clear()
})
afterEach(() => {
  cleanup()
  Reflect.deleteProperty(navigator, "locks")
})

describe("a message that didn't reach the agent", () => {
  it.each([
    ["on the desktop", (node: ReactNode) => node],
    [
      "on the phone",
      (node: ReactNode) => <MobileUiProvider>{node}</MobileUiProvider>,
    ],
  ])("stays, and goes again only when asked, %s", async (_where, around) => {
    const user = userEvent.setup()
    render(wrap(around(<Surface />)))
    expect(screen.queryByRole("list")).toBeNull()
    const send = track()
    act(() => {
      send.onDispatch()
      send.failed({ code: "task_execution_failed", message: "refused" })
    })
    const item = screen.getByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "not_sent")
    expect(item).toHaveTextContent("Not sent")
    expect(item).toHaveTextContent("fix it")
    expect(item).toHaveTextContent("refused")
    expect(onSend).not.toHaveBeenCalled()

    await user.click(screen.getByRole("button", { name: "Send again" }))
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, "plan")
    expect(screen.queryByRole("list")).toBeNull()
  })

  it("can be dropped", async () => {
    const user = userEvent.setup()
    render(wrap(<Surface />))
    act(() => track().failed(new Error("no connection")))
    const dismiss = screen.getByRole("button", { name: "Dismiss" })
    expect(decorPartOf(dismiss, "notice")).not.toBeNull()
    await user.click(dismiss)
    expect(unsent()).toHaveLength(0)
    expect(onSend).not.toHaveBeenCalled()
  })

  it("waits for the agent before it can go again", () => {
    render(wrap(<Surface canSend={false} />))
    act(() => track().failed(new Error("no connection")))
    expect(screen.getByRole("button", { name: "Send again" })).toBeDisabled()
  })
})

describe("a message left by a window that is gone", () => {
  it("restored_rows_never_autosend", async () => {
    // Nobody holds that window's lock any more.
    Object.defineProperty(navigator, "locks", {
      value: {
        request: async (...args: unknown[]) =>
          (args[args.length - 1] as (lock: unknown) => unknown)({}),
      },
      configurable: true,
    })
    const left = `codeg:queue:local:${ROW}:gone`
    localStorage.setItem(
      left,
      JSON.stringify({
        savedAt: Date.now(),
        rows: [
          { opId: OP, draft, modeId: null, delivery: "not_sent", reason: null },
        ],
      })
    )
    render(wrap(<Surface />))

    const item = await screen.findByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "not_sent")
    expect(item).toHaveTextContent("fix it")
    expect(selectQueued(useUnsentPromptsStore.getState(), ROW)).toEqual([])
    expect(onSend).not.toHaveBeenCalled()
    expect(localStorage.getItem(left)).toBeNull()
  })
})

describe("a message that isn't whole any more", () => {
  it("a_held_prompt_is_only_offered_for_editing", async () => {
    const user = userEvent.setup()
    render(wrap(<Surface />))
    const send = trackPromptSend(
      { conversationId: ROW, runtimeConversationId: RUNTIME },
      { opId: OP, draft, modeId: null, held: true }
    )
    act(() => send.failed({ code: "not_found", message: "no longer kept" }))
    expect(screen.queryByRole("button", { name: "Send again" })).toBeNull()

    await user.click(
      screen.getByRole("button", { name: "Put back in the message box" })
    )
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(draft.blocks)
    expect(onSend).not.toHaveBeenCalled()
    expect(screen.queryByRole("list")).toBeNull()
  })

  it("says that an attachment is missing", () => {
    render(wrap(<Surface />))
    const lost = (opId: string, blocks: PromptDraft["blocks"]) =>
      addUnsentPrompt(ROW, {
        opId,
        draft: { blocks, displayText: "look at this" },
        modeId: null,
        delivery: "not_sent",
        reason: null,
        attachmentsLost: true,
      })
    act(() => lost("text", [{ type: "text", text: "look at this" }]))
    expect(screen.getByRole("listitem")).toHaveTextContent(
      "An attachment was too large to keep"
    )
    expect(screen.getByRole("button", { name: "Send again" })).toBeEnabled()

    // Nothing is left of one that was only a picture.
    act(() => {
      removeUnsentPrompt(ROW, "text")
      lost("picture", [])
    })
    expect(screen.getAllByRole("button")).toHaveLength(1)
    expect(screen.getByRole("button", { name: "Dismiss" })).toBeEnabled()
  })
})

it("says why the conversation didn't go to the agent it was for", () => {
  render(wrap(<Surface />))
  act(() =>
    track().failed({
      code: "source_not_switched",
      message: "couldn't switch to pi: not signed in",
      params: { to: "pi", message: "not signed in" },
    })
  )
  const item = screen.getByRole("listitem")
  expect(item).toHaveAttribute("data-delivery", "not_sent")
  expect(item).toHaveTextContent("not signed in")
  expect(item).not.toHaveTextContent("couldn't switch")
})

describe("a message written for the agent the conversation has left", () => {
  it("goes again without that one's mode", async () => {
    const user = userEvent.setup()
    const on = (instance: string) =>
      useConversationSourceStore.setState({
        sources: { [ROW]: { conversation_id: ROW, instance } },
      })
    on("codex")
    render(wrap(<Surface />))
    act(() => track().failed({ code: "task_execution_failed", message: "no" }))
    act(() => on("claude_code"))
    await user.click(screen.getByRole("button", { name: "Send again" }))
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, null)
    resetConversationSourcesForTest()
  })
})

describe("a message whose fate is unknown", () => {
  it("is said to maybe not have arrived when its answer was lost", () => {
    render(wrap(<Surface />))
    const send = track()
    act(() => {
      send.onDispatch()
      send.failed(new TypeError("Failed to fetch"))
    })
    const item = screen.getByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "unconfirmed")
    expect(item).toHaveTextContent("This message may not have arrived")
  })

  it("is listed when its turn failed without it, never sent by itself", () => {
    render(wrap(<Surface />))
    act(() => track().onDispatch())
    expect(screen.queryByRole("list")).toBeNull()
    show({ turns: [FAILED_TURN] })
    const item = screen.getByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "unconfirmed")
    expect(item).toHaveTextContent("the agent went away")
    // One place only: it no longer reads as sent in the conversation.
    expect(optimistic()).toHaveLength(0)
    expect(onSend).not.toHaveBeenCalled()
  })

  it("leaves the list when it turns up after all", () => {
    act(() =>
      addUnsentPrompt(ROW, {
        opId: OP,
        draft,
        modeId: null,
        delivery: "unconfirmed",
        reason: null,
      })
    )
    render(wrap(<Surface />))
    expect(screen.getByRole("listitem")).toBeInTheDocument()
    show({
      turns: [{ turn_id: "t1", attempt: 1 }],
      items: [
        {
          id: "u1",
          turn_id: "t1",
          status: "completed",
          type: "user_message",
          source: "prompt",
          content: [{ type: "text", text: "fix it" }],
          op_id: OP,
        },
      ],
    })
    expect(screen.queryByRole("list")).toBeNull()
  })
})

it("stops watching a message that arrived", () => {
  render(wrap(<Surface />))
  act(() => track().onDispatch())
  const watched = () => selectSent(useUnsentPromptsStore.getState(), ROW)
  expect(watched()).toHaveLength(1)
  // What the runtime store does on delivery, and a surface on a bounce.
  act(() => runtime().actions.removeOptimisticTurn(RUNTIME, OP))
  expect(watched()).toHaveLength(0)
  expect(unsent()).toHaveLength(0)
})
