import {
  act,
  cleanup,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import { useMessageQueue } from "@/hooks/use-message-queue"
import enMessages from "@/i18n/messages/en.json"
import type {
  Item,
  TranscriptSnapshot,
  TurnSummary,
} from "@/lib/agent-contract"
import { acpPromptsSent } from "@/lib/api"
import type { MessageTurn, PromptDelivery, PromptDraft } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  selectTimelineView,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  addUnsentPrompt,
  forgetPrompts,
  removeUnsentPrompt,
  resetUnsentPrompts,
  selectQueued,
  selectSent,
  selectUnsent,
  setQueueAside,
  stopSending,
  transcriptHoldsPrompt,
  useUnsentPromptsStore,
  type UnsentPrompt,
} from "@/stores/unsent-prompts-store"

import {
  trackPromptSend,
  UnsentPromptList,
  useUnsentPrompts,
  type TrackedPrompt,
} from "./unsent-prompts"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

// Which skills there are to call is told in `use-message-queue.test.ts`.
vi.mock("@/hooks/use-agent-skills", () => ({
  knownAgentSkills: () => [],
  useAgentSkills: () => [],
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  acpPromptsSent: vi.fn(),
}))

const ROW = 5
const RUNTIME = -1
const OP = "op-1"
const draft: PromptDraft = {
  blocks: [{ type: "text", text: "fix it" }],
  displayText: "fix it",
}
const asked = vi.mocked(acpPromptsSent)
const onSend = vi.fn()
const onPutBack = vi.fn()

/** The backend is asked about the message; it answers when told to. */
function record() {
  let answer: (known: Record<string, PromptDelivery>) => void = () => {}
  asked.mockReturnValue(
    new Promise((resolve) => {
      answer = resolve
    })
  )
  return (delivery: PromptDelivery) =>
    act(async () => answer({ [OP]: delivery }))
}

const runtime = () => useConversationRuntimeStore.getState()
const session = () => runtime().byConversationId.get(RUNTIME)
const optimistic = () => session()?.optimisticTurns ?? []
const unsent = () => selectUnsent(useUnsentPromptsStore.getState(), ROW)
const watched = () => selectSent(useUnsentPromptsStore.getState(), ROW)

function Surface({
  canSend = true,
  behindCutOff,
}: {
  canSend?: boolean
  behindCutOff?: boolean
}) {
  const prompts = useUnsentPrompts(ROW, RUNTIME)
  return (
    <UnsentPromptList
      owner={ROW}
      prompts={prompts}
      canSend={canSend}
      behindCutOff={behindCutOff}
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

function show(snapshot: Partial<TranscriptSnapshot>, connection = "conn-1") {
  act(() => {
    runtime().actions.setTranscript(
      RUNTIME,
      transcriptFromSnapshot({ seq: 1, session: {}, ...snapshot }, connection)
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
    { owner: ROW, runtimeConversationId: RUNTIME },
    { opId: OP, draft, modeId: "plan" }
  )
}

/** The same, gone to the backend. */
function dispatch(): TrackedPrompt {
  let send!: TrackedPrompt
  act(() => {
    send = track()
    send.onDispatch()
  })
  return send
}

const FAILED_TURN = {
  turn_id: "t1",
  attempt: 1,
  stop_reason: "error",
  failure: { class: "transport", message: "the agent went away" },
} as const

/** The message in the conversation, or a history's copy of it (no `opId`). */
const message = (id: string, opId?: string, text = "fix it"): Item => ({
  id,
  turn_id: "t1",
  status: "completed",
  type: "user_message",
  source: "prompt",
  content: [{ type: "text", text }],
  op_id: opId,
})
const MESSAGE = message("u1", OP)

/** Lists a message as a window that is gone left it, with nobody holding that
 *  window's lock any more. Answers where it was stored. */
function leave(prompt: Partial<UnsentPrompt>): string {
  Object.defineProperty(navigator, "locks", {
    value: {
      request: async (...args: unknown[]) =>
        (args[args.length - 1] as (lock: unknown) => unknown)({}),
    },
    configurable: true,
  })
  const key = `codeg:queue:local:${ROW}:gone`
  const row = { opId: OP, draft, modeId: null, reason: null, ...prompt }
  localStorage.setItem(
    key,
    JSON.stringify({ savedAt: Date.now(), rows: [row] })
  )
  return key
}

/** Runs what is due within `ms`. */
const wait = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })

beforeEach(() => {
  asked.mockReset().mockResolvedValue({})
  onSend.mockReset()
  onPutBack.mockReset()
  resetUnsentPrompts()
  resetConversationRuntimeStore()
  localStorage.clear()
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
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
    const send = dispatch()
    act(() =>
      send.failed({ code: "task_execution_failed", message: "refused" })
    )
    const item = screen.getByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "not_sent")
    expect(item).toHaveTextContent("Not sent")
    expect(item).toHaveTextContent("fix it")
    expect(item).toHaveTextContent("refused")
    expect(onSend).not.toHaveBeenCalled()

    await user.click(screen.getByRole("button", { name: "Send again" }))
    // Under its own id: it goes out once, whatever became of the first try.
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, "plan", {
      opId: OP,
      sentAt: expect.any(Number),
    })
    expect(screen.queryByRole("list")).toBeNull()
    expect(asked).not.toHaveBeenCalled()
  })

  it("stays listed when it can't be sent right now", async () => {
    const user = userEvent.setup()
    render(wrap(<Surface />))
    act(() => track().failed(new Error("no connection")))
    onSend.mockReturnValue(false)
    await user.click(screen.getByRole("button", { name: "Send again" }))
    expect(onSend).toHaveBeenCalledTimes(1)
    expect(screen.getByRole("listitem")).toHaveTextContent("fix it")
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
    const left = leave({ delivery: "not_sent" })
    render(wrap(<Surface />))

    const item = await screen.findByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "not_sent")
    expect(item).toHaveTextContent("fix it")
    expect(selectQueued(useUnsentPromptsStore.getState(), ROW)).toEqual([])
    expect(onSend).not.toHaveBeenCalled()
    expect(localStorage.getItem(left)).toBeNull()
    expect(asked).not.toHaveBeenCalled()
  })

  it.each<[PromptDelivery, string | null]>([
    ["sent", null],
    ["notSent", "Not sent"],
    ["unknown", "This message may not have arrived"],
  ])(
    "is asked about when it was on its way, and is %s",
    async (known, words) => {
      const answer = record()
      leave({ delivery: "unconfirmed", sentAt: Date.now() - 60_000 })
      render(wrap(<Surface />))
      await waitFor(() => expect(asked).toHaveBeenCalledTimes(1))
      expect(asked.mock.calls[0][0]).toEqual([OP])
      // Nothing is said of it before the answer.
      expect(screen.queryByRole("list")).toBeNull()

      await answer(known)
      if (words) {
        expect(screen.getByRole("listitem")).toHaveTextContent(words)
      } else {
        expect(screen.queryByRole("list")).toBeNull()
        expect(unsent()).toEqual([])
      }
      expect(asked).toHaveBeenCalledTimes(1)
      expect(onSend).not.toHaveBeenCalled()
    }
  )

  it.each<[PromptDelivery, number]>([
    ["sent", 0],
    ["unknown", 1],
  ])(
    "is asked about once more when nobody could say, and is %s",
    async (known, listed) => {
      const answer = record()
      leave({ delivery: "unknown", sentAt: Date.now() - 60_000 })
      render(wrap(<Surface />))
      await waitFor(() => expect(asked).toHaveBeenCalledTimes(1))
      expect(screen.queryByRole("list")).toBeNull()

      await answer(known)
      expect(screen.queryAllByRole("listitem")).toHaveLength(listed)
      expect(asked).toHaveBeenCalledTimes(1)
    }
  )

  it("is shown when the answer is long in coming", async () => {
    vi.useFakeTimers()
    const answer = record()
    leave({ delivery: "unconfirmed", sentAt: Date.now() - 60_000 })
    render(wrap(<Surface />))
    await wait(0)
    expect(asked).toHaveBeenCalledTimes(1)
    await wait(4_000)
    expect(screen.queryByRole("list")).toBeNull()
    await wait(1_000)
    expect(screen.getByRole("listitem")).toHaveTextContent(
      "This message may not have arrived"
    )
    await answer("sent")
    expect(screen.queryByRole("list")).toBeNull()
  })

  it("isn't listed while the conversation shows it", async () => {
    vi.useFakeTimers()
    const answer = record()
    leave({ delivery: "unconfirmed", sentAt: Date.now() - 60_000 })
    render(wrap(<Surface />))
    show({ turns: [{ turn_id: "t1", attempt: 1 }], items: [MESSAGE] })
    await wait(6_000)
    expect(asked).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole("list")).toBeNull()

    // The agent refused it, which the conversation doesn't tell.
    await answer("notSent")
    expect(screen.getByRole("listitem")).toHaveTextContent("Not sent")
    expect(transcriptHoldsPrompt(session(), OP)).toBe(false)
  })
})

describe("a message that isn't whole any more", () => {
  it("a_held_prompt_is_only_offered_for_editing", async () => {
    const user = userEvent.setup()
    render(wrap(<Surface />))
    act(() =>
      trackPromptSend(
        { owner: ROW, runtimeConversationId: RUNTIME },
        { opId: OP, draft, modeId: null, held: true }
      ).failed({ code: "not_found", message: "no longer kept" })
    )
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
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, null, undefined)
    resetConversationSourcesForTest()
  })
})

describe("a message whose fate is unknown", () => {
  it("leaves the list when the server says that it was sent", async () => {
    const answer = record()
    render(wrap(<Surface />))
    const send = dispatch()
    act(() => send.failed(new TypeError("Failed to fetch")))
    const item = screen.getByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "unconfirmed")
    expect(item).toHaveTextContent("This message may not have arrived")
    expect(item).not.toHaveTextContent("Failed to fetch")

    await answer("sent")
    expect(screen.queryByRole("list")).toBeNull()
    expect(asked).toHaveBeenCalledExactlyOnceWith([OP], { untilAnswered: true })
    expect(onSend).not.toHaveBeenCalled()
  })

  it.each<[PromptDelivery, string, unknown]>([
    ["notSent", "Not sent", { opId: OP, sentAt: expect.any(Number) }],
    // The server never sends that id again.
    ["unknown", "This message may not have arrived", undefined],
  ])("goes again as it must when it is %s", async (known, words, before) => {
    const answer = record()
    const user = userEvent.setup()
    render(wrap(<Surface />))
    const send = dispatch()
    act(() => send.failed(new TypeError("Failed to fetch")))
    await answer(known)
    expect(screen.getByRole("listitem")).toHaveTextContent(words)
    await user.click(screen.getByRole("button", { name: "Send again" }))
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, "plan", before)
  })

  it("goes again under its id when the server couldn't be asked", async () => {
    asked.mockRejectedValue(new TypeError("Failed to fetch"))
    const user = userEvent.setup()
    render(wrap(<Surface />))
    const send = dispatch()
    await act(async () => send.failed(new TypeError("Failed to fetch")))
    expect(asked).toHaveBeenCalledTimes(1)
    expect(screen.getByRole("listitem")).toHaveTextContent(
      "This message may not have arrived"
    )
    await user.click(screen.getByRole("button", { name: "Send again" }))
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, "plan", {
      opId: OP,
      sentAt: expect.any(Number),
    })
  })

  it("is asked about once each time its conversation opens", async () => {
    asked.mockResolvedValue({ [OP]: "unknown" })
    act(() =>
      addUnsentPrompt(ROW, {
        opId: OP,
        draft,
        modeId: null,
        delivery: "unknown",
        sentAt: Date.now(),
        reason: null,
      })
    )
    for (const times of [1, 2]) {
      const view = render(wrap(<Surface />))
      expect(await screen.findByRole("listitem")).toHaveTextContent(
        "This message may not have arrived"
      )
      expect(asked).toHaveBeenCalledTimes(times)
      view.unmount()
    }
  })

  it("is only listed on a server that keeps no record", async () => {
    const user = userEvent.setup()
    render(wrap(<Surface />))
    const send = dispatch()
    act(() => {
      send.watch.onNoRecord?.()
      send.failed(new TypeError("Failed to fetch"))
    })
    const item = screen.getByRole("listitem")
    expect(item).toHaveAttribute("data-delivery", "unconfirmed")
    expect(item).toHaveTextContent("This message may not have arrived")
    await user.click(screen.getByRole("button", { name: "Send again" }))
    expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, "plan", undefined)
    expect(asked).not.toHaveBeenCalled()
  })

  it("is listed when its turn failed without it, never sent by itself", () => {
    render(wrap(<Surface />))
    const send = dispatch()
    act(() => send.watch.onNoRecord?.())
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
      items: [MESSAGE],
    })
    expect(screen.queryByRole("list")).toBeNull()
  })
})

describe("a message whose turn ended badly", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  it.each<[string, Item[]]>([
    ["without it in the conversation", []],
    ["with it in the conversation", [MESSAGE]],
  ])("is listed once when it wasn't sent, %s", async (_where, items) => {
    const answer = record()
    render(wrap(<Surface />))
    dispatch()
    show({ turns: [FAILED_TURN], items })
    await wait(1_000)
    // It stays where it is until the server has answered.
    expect(screen.queryByRole("list")).toBeNull()
    expect(optimistic()).toHaveLength(items.length > 0 ? 0 : 1)

    await answer("notSent")
    const item = screen.getByRole("listitem")
    expect(item).toHaveTextContent("Not sent")
    expect(item).toHaveTextContent("the agent went away")
    expect(optimistic()).toHaveLength(0)
    expect(transcriptHoldsPrompt(session(), OP)).toBe(false)
    expect(onSend).not.toHaveBeenCalled()
  })

  it("stays in the conversation when the agent has it", async () => {
    const answer = record()
    render(wrap(<Surface />))
    dispatch()
    show({ turns: [FAILED_TURN], items: [MESSAGE] })
    await wait(1_000)
    await answer("sent")
    expect(screen.queryByRole("list")).toBeNull()
    expect(transcriptHoldsPrompt(session(), OP)).toBe(true)
    expect(watched()).toEqual([])
  })

  it.each<[string, TurnSummary]>([
    ["failed", FAILED_TURN],
    ["was stopped", { turn_id: "t1", attempt: 1, stop_reason: "cancelled" }],
  ])(
    "holds nothing up when it was sent, but its turn %s without it",
    async (_how, ended) => {
      const shown = () =>
        selectTimelineView(runtime(), RUNTIME).map(({ key }) => key)
      const answer = record()
      render(wrap(<Surface />))
      dispatch()
      show({ turns: [ended] })
      await wait(1_000)
      await answer("sent")
      expect(unsent()).toEqual([])
      expect(watched()).toEqual([])
      // What the queue waits for, and an edit is refused for.
      expect(session()?.syncState).toBe("idle")
      expect(optimistic()).toEqual([])
      // It is still there to be read, not as one on its way.
      const [view] = selectTimelineView(runtime(), RUNTIME)
      expect(view.items).toMatchObject([{ op_id: OP, status: "completed" }])
      expect(shown()).toEqual([`optimistic:${OP}`, "t1"])

      // The next one goes, and so does what is queued behind that.
      const next = "op-2"
      const turn: MessageTurn = {
        id: next,
        role: "user",
        blocks: [{ type: "text", text: "and then this" }],
        timestamp: "2026-12-24T10:01:00Z",
      }
      act(() => runtime().actions.appendOptimisticTurn(RUNTIME, turn, next))
      expect(session()?.syncState).toBe("awaiting_persist")
      const echo = { ...message("u2", next), turn_id: "t2" }
      const turns = [ended, { turn_id: "t2", attempt: 1 }]
      show({ turns, items: [echo] })
      expect(session()?.syncState).toBe("idle")
      expect(optimistic()).toEqual([])
      expect(shown()).toEqual([`optimistic:${OP}`, "t1", "t2"])

      // Once its turn has it after all, it is there once.
      show({ turns, items: [message("h1"), echo] })
      expect(shown()).toEqual(["t1", "t2"])
    }
  )

  it.each<[string, Item[], number]>([
    ["listed under its id", [], 1],
    ["left in the conversation that has it", [MESSAGE], 0],
  ])(
    "is %s when the server couldn't be asked",
    async (_where, items, listed) => {
      asked.mockRejectedValue(new TypeError("Failed to fetch"))
      render(wrap(<Surface />))
      dispatch()
      show({ turns: [FAILED_TURN], items })
      await wait(1_000)
      const row = {
        opId: OP,
        sentAt: expect.any(Number),
        delivery: "unconfirmed",
      }
      expect(unsent()).toMatchObject(listed ? [row] : [])
      expect(screen.queryAllByRole("listitem")).toHaveLength(listed)
      expect(optimistic()).toHaveLength(0)
      expect(transcriptHoldsPrompt(session(), OP)).toBe(!listed)
    }
  )
})

describe("the end of a send", () => {
  it("comes with the message's own, and nothing that comes back is news", () => {
    const { watch } = dispatch()
    expect(watch.signal?.aborted).toBe(false)
    expect(watch.isOver?.()).toBe(false)
    act(() => forgetPrompts(ROW))
    expect(watch.signal?.aborted).toBe(true)
    expect(watch.isOver?.()).toBe(true)
  })

  it("comes with Stop, which leaves open what became of the message", () => {
    const { watch } = dispatch()
    act(() => stopSending(ROW))
    expect(watch.signal?.aborted).toBe(true)
    expect(watch.isOver?.()).toBe(false)
  })

  it("comes with the last tab, and the message is asked about in the next", async () => {
    const answer = record()
    const view = render(wrap(<Surface />))
    const { watch } = dispatch()
    view.unmount()
    act(() => {
      setQueueAside(ROW)
      resetConversationRuntimeStore()
    })
    expect(watch.isOver?.()).toBe(true)
    expect(asked).not.toHaveBeenCalled()

    render(wrap(<Surface />))
    await waitFor(() => expect(asked).toHaveBeenCalledTimes(1))
    expect(screen.queryByRole("list")).toBeNull()
    await answer("notSent")
    expect(screen.getByRole("listitem")).toHaveTextContent("Not sent")
    expect(onSend).not.toHaveBeenCalled()
  })

  it("leaves the message in one place where another view shows it", async () => {
    const answer = record()
    render(wrap(<Surface />))
    dispatch()
    act(() => setQueueAside(ROW))
    expect(optimistic()).toHaveLength(1)
    expect(screen.queryByRole("list")).toBeNull()
    await answer("unknown")
    expect(optimistic()).toHaveLength(0)
    expect(screen.getByRole("listitem")).toBeInTheDocument()
  })
})

it("goes back into the queue ahead of what was written since, as the same message", () => {
  const { result } = renderHook(() => useMessageQueue(ROW))
  const later: PromptDraft = {
    blocks: [{ type: "text", text: "and then this" }],
    displayText: "and then this",
  }
  const send = dispatch()
  act(() => result.current.enqueue(later, null))
  act(() => send.requeued(result.current.requeueFront, draft, "ph-1"))
  expect(result.current.queue).toMatchObject([
    {
      draft,
      modeId: "plan",
      promptHandle: "ph-1",
      sent: { opId: OP, sentAt: expect.any(Number) },
    },
    { draft: later },
  ])
  expect(watched()).toEqual([])
})

describe("a message whose conversation has another connection since", () => {
  /** It went out, as the server said, and nothing more was heard. */
  function send() {
    show({ turns: [] })
    const sent = dispatch()
    act(() => sent.admitted())
  }

  it("is in the conversation once when the history has it", async () => {
    const answer = record()
    render(wrap(<Surface />))
    send()
    // Codeg was started anew: no history knows an id of ours.
    show(
      {
        turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" }],
        items: [message("h1")],
      },
      "conn-2"
    )
    await answer("sent")
    expect(optimistic()).toHaveLength(0)
    expect(session()?.transcript?.items).toHaveLength(1)
    expect(screen.queryByRole("list")).toBeNull()
  })

  it.each<[string, Partial<TranscriptSnapshot>]>([
    ["doesn't show it", { turns: [] }],
    [
      "has it under no id",
      {
        turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" }],
        items: [message("h1")],
      },
    ],
  ])(
    "is listed under its id when the server couldn't be asked and that one %s",
    async (_what, snapshot) => {
      asked.mockRejectedValue({
        code: "database_error",
        message: "database is locked",
      })
      const user = userEvent.setup()
      render(wrap(<Surface />))
      send()
      show(snapshot, "conn-2")
      expect(await screen.findByRole("listitem")).toHaveTextContent(
        "This message may not have arrived"
      )
      // What the queue waits for, and an edit is refused for.
      expect(session()?.syncState).toBe("idle")
      expect(optimistic()).toEqual([])
      expect(watched()).toEqual([])
      expect(session()?.transcript?.items).toEqual(snapshot.items ?? [])

      await user.click(screen.getByRole("button", { name: "Send again" }))
      expect(onSend).toHaveBeenCalledExactlyOnceWith(draft, "plan", {
        opId: OP,
        sentAt: expect.any(Number),
      })
    }
  )

  it("stays where it is until that one shows it", async () => {
    const answer = record()
    render(wrap(<Surface />))
    send()
    show({ turns: [] }, "conn-2")
    await answer("sent")
    expect(optimistic()).toHaveLength(1)
    expect(screen.queryByRole("list")).toBeNull()

    show({ turns: [{ turn_id: "t1", attempt: 1 }], items: [MESSAGE] }, "conn-2")
    expect(optimistic()).toHaveLength(0)
    expect(transcriptHoldsPrompt(session(), OP)).toBe(true)
  })

  it("is listed when nobody can say what became of it", async () => {
    const answer = record()
    render(wrap(<Surface />))
    send()
    show({ turns: [] }, "conn-2")
    await answer("unknown")
    expect(optimistic()).toHaveLength(0)
    expect(screen.getByRole("listitem")).toHaveTextContent(
      "This message may not have arrived"
    )
  })
})

describe("a message whose turn Codeg's closing cut off", () => {
  const SENT = Date.parse("2026-12-31T10:00:00Z")
  const saved = (seconds: number, text?: string): Item => ({
    ...message("h1", undefined, text),
    at: new Date(SENT + seconds * 1000).toISOString(),
  })

  const picture: PromptDraft = {
    ...draft,
    blocks: [
      ...draft.blocks,
      { type: "image", data: "aGk=", mime_type: "image/png" },
    ],
  }

  const code: PromptDraft = {
    blocks: [{ type: "text", text: "if ok:\n    go()\n" }],
    displayText: "if ok:\n    go()",
  }

  it.each<[string, Item, boolean, { sent?: PromptDraft; on?: string }?]>([
    ["is in the history, and not to be sent again", saved(2), false],
    ["is found by a time in whole seconds", saved(-0.7), false],
    ["is listed beside an older one like it", saved(-20), true],
    ["is listed beside a later one", saved(90, "and the tests"), true],
    ["is found with its picture", saved(2), false, { sent: picture }],
    [
      "is found with its lines and indents",
      saved(2, "if ok:\r\n    go()"),
      false,
      { sent: code },
    ],
    [
      "is listed beside one indented otherwise",
      saved(2, "if ok:\n  go()"),
      true,
      { sent: code },
    ],
    // Written before the message goes out, and the agent may remember nothing.
    [
      "is listed where only Codeg wrote it down",
      saved(2),
      true,
      { on: "trae" },
    ],
    [
      "is listed where a custom agent has it from Codeg",
      saved(2),
      true,
      { on: "custom:glm" },
    ],
  ])("%s", async (_what, item, listed, { sent = draft, on } = {}) => {
    vi.useFakeTimers({ now: SENT + 300_000, shouldAdvanceTime: true })
    // The agent had no occasion to confirm it before.
    const answer = record()
    leave({ delivery: "unconfirmed", draft: sent, sentAt: SENT })
    render(wrap(<Surface />))
    show({
      session: { instance: on },
      turns: [{ turn_id: "t1", attempt: 1 }],
      items: [item],
    })
    await vi.waitFor(() => expect(asked).toHaveBeenCalledTimes(1))
    await answer("unknown")
    expect(screen.queryAllByRole("listitem")).toHaveLength(listed ? 1 : 0)
    expect(unsent()).toHaveLength(listed ? 1 : 0)
    // It stays in the conversation either way.
    expect(session()?.transcript?.items).toEqual([item])
  })

  it("is listed where only Codeg wrote it down, with another agent since", async () => {
    vi.useFakeTimers({ now: SENT + 300_000, shouldAdvanceTime: true })
    const answer = record()
    leave({ delivery: "unconfirmed", sentAt: SENT })
    render(wrap(<Surface />))
    const moved: Item = {
      id: "s1",
      status: "completed",
      type: "segment_boundary",
      from_instance: "trae",
      to_instance: "codex",
      method: "fresh_with_handoff",
      reason: "manual",
    }
    show({
      session: { instance: "codex" },
      turns: [{ turn_id: "t1", attempt: 1 }],
      items: [saved(2), moved],
    })
    await vi.waitFor(() => expect(asked).toHaveBeenCalledTimes(1))
    await answer("unknown")
    expect(screen.getAllByRole("listitem")).toHaveLength(1)
    expect(unsent()).toHaveLength(1)
  })

  it("leaves going on to that turn's button when it waited behind it", async () => {
    const user = userEvent.setup()
    leave({ delivery: "not_sent" })
    render(wrap(<Surface behindCutOff />))
    expect(await screen.findByRole("listitem")).toHaveTextContent("Not sent")
    expect(screen.queryByRole("button", { name: "Send again" })).toBeNull()
    await user.click(
      screen.getByRole("button", { name: "Put back in the message box" })
    )
    expect(onPutBack).toHaveBeenCalledExactlyOnceWith(draft.blocks)
    expect(unsent()).toEqual([])
    expect(onSend).not.toHaveBeenCalled()
  })
})

it.each([
  ["on the desktop", (node: ReactNode) => node],
  [
    "on the phone",
    (node: ReactNode) => <MobileUiProvider>{node}</MobileUiProvider>,
  ],
])("has one quiet line while the server is silent, %s", (_where, around) => {
  render(wrap(around(<Surface />)))
  const send = dispatch()
  expect(screen.queryByRole("status")).toBeNull()
  act(() => send.watch.onSilence?.(true))
  expect(screen.getByRole("status")).toHaveTextContent(
    "Waiting for a connection to confirm your message."
  )
  expect(screen.queryByRole("list")).toBeNull()
  act(() => send.watch.onSilence?.(false))
  expect(screen.queryByRole("status")).toBeNull()
})

describe("a message that took the conversation to another agent", () => {
  const on = (source: { instance: string; unsettled?: string }) =>
    act(() =>
      useConversationSourceStore.setState({
        sources: { [ROW]: { conversation_id: ROW, ...source } },
      })
    )
  beforeEach(() => {
    on({ instance: "codex", unsettled: "codex" })
  })
  afterEach(() => {
    cleanup()
    resetConversationSourcesForTest()
  })

  it("isn't listed while a card asks about it", async () => {
    asked.mockResolvedValue({ [OP]: "unknown" })
    render(wrap(<Surface />))
    const send = dispatch()
    await act(async () => send.failed(new TypeError("Failed to fetch")))
    expect(unsent()).toMatchObject([{ delivery: "unknown" }])
    expect(screen.queryByRole("list")).toBeNull()

    // The user keeps the new agent: that settles the message as well.
    const answer = record()
    on({ instance: "codex" })
    expect(screen.queryByRole("list")).toBeNull()
    await answer("sent")
    expect(unsent()).toEqual([])
  })

  it("stays in the conversation meanwhile", async () => {
    vi.useFakeTimers()
    render(wrap(<Surface />))
    dispatch()
    show({ turns: [FAILED_TURN] })
    await wait(2_000)
    expect(optimistic()).toHaveLength(1)
    expect(unsent()).toEqual([])
    expect(asked).not.toHaveBeenCalled()
  })
})

it("stops watching a message that arrived", () => {
  render(wrap(<Surface />))
  const send = dispatch()
  // What the runtime store does on delivery, and a surface on a bounce.
  act(() => runtime().actions.removeOptimisticTurn(RUNTIME, OP))
  // Unanswered it is still stored, and asked about should the page go now.
  expect(watched()).toHaveLength(1)
  act(() => send.admitted())
  expect(watched()).toHaveLength(0)
  expect(unsent()).toHaveLength(0)
})
