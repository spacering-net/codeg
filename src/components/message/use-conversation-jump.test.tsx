/**
 * Going to a message of a conversation: which view takes a jump, how the
 * message is loaded and its row found, what holds the thread there, and what
 * is said when it can't be reached.
 *
 * Renders the real `MessageListView` against the runtime store. The virtual
 * list is a plain one that writes down what it is told to scroll to, and the
 * thread hands out a bottom lock of the test's own.
 */
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import {
  useImperativeHandle,
  type ComponentProps,
  type ReactNode,
  type Ref,
  type RefObject,
} from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type {
  Item,
  TranscriptPage,
  TranscriptSnapshot,
  TurnSummary,
} from "@/lib/agent-contract"
import type { ConversationPlace } from "@/lib/api/conversation-search"
import {
  useConversationJumpStore,
  type JumpTarget,
} from "@/stores/conversation-jump-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"
import {
  applyFixtureEvents,
  FIXTURE_CONNECTION,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { MessageScrollContextValue } from "./message-scroll-context"
import type { ThreadRenderItem } from "./message-list-view"

const { api, scrolledTo, short, placed, listDrawn, thread, toast } = vi.hoisted(
  () => {
    const state = { isAtBottom: true }
    return {
      api: {
        locate: vi.fn(),
        find: vi.fn(),
        livePage: vi.fn(),
        history: vi.fn(),
        historyPage: vi.fn(),
      },
      /** The keys of the rows the list was scrolled to. */
      scrolledTo: [] as string[],
      /** How many more times a scroll is found to have fallen short. */
      short: { times: 0 },
      /** The row the list is at. */
      placed: { key: null as string | null },
      /** Called each time the list is drawn. */
      listDrawn: vi.fn(),
      thread: {
        state,
        scrollRef: { current: null as HTMLElement | null },
        scrollToBottom: vi.fn(),
        stopScroll: vi.fn(() => {
          state.isAtBottom = false
        }),
      },
      toast: {
        warning: vi.fn(),
        error: vi.fn(() => "failed"),
        dismiss: vi.fn(),
      },
    }
  }
)

vi.mock("sonner", () => ({ toast }))
vi.mock("@/lib/api/conversation-search", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/conversation-search")>()),
  locateConversationMatch: api.locate,
  findInConversation: api.find,
}))
vi.mock("@/lib/api/transcript", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/transcript")>()),
  getTranscriptPage: api.livePage,
}))
vi.mock("@/lib/api/history-transcript", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/history-transcript")>()),
  getConversationTranscript: api.history,
  getConversationTranscriptPage: api.historyPage,
}))
vi.mock("@/lib/api/reply-stats", () => ({ getReplyStats: async () => [] }))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: async () => [],
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => false }))
// No assistants' roster read here: whether a reply can be checked is not what
// this file is about.
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  usageLimitsSnapshot: vi.fn(() => new Promise(() => {})),
  getFolderConversation: vi.fn(() => new Promise(() => {})),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    items,
    renderItem,
    scrollApiRef,
  }: {
    items: ThreadRenderItem[]
    renderItem: (item: ThreadRenderItem, index: number) => ReactNode
    scrollApiRef: RefObject<MessageScrollContextValue | null>
  }) => {
    listDrawn()
    scrollApiRef.current = {
      scrollToIndex: () => {},
      alignRow: (index: number) => {
        const { key } = items[index]!
        const there = placed.key === key
        if (there && short.times <= 0) return true
        if (there) short.times -= 1
        placed.key = key
        scrolledTo.push(key)
        return false
      },
      revealFromAbove: () => {},
    }
    return (
      <>
        {items.map((item, index) => (
          <div key={item.key} data-row={item.key}>
            {renderItem(item, index)}
          </div>
        ))}
      </>
    )
  },
}))
vi.mock("@/components/ai-elements/message-thread", () => ({
  MessageThread: function MessageThread({
    children,
    contextRef,
  }: {
    children: ReactNode
    contextRef?: Ref<unknown>
  }) {
    useImperativeHandle(contextRef, () => thread)
    return <div>{children}</div>
  },
  MessageThreadScrollButton: () => null,
}))
vi.mock("use-stick-to-bottom", () => ({
  useStickToBottomContext: () => ({ scrollToBottom: () => {} }),
}))
vi.mock("@/components/chat/agent-plan-overlay", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/chat/agent-plan-overlay")
  >()),
  AgentPlanOverlay: () => null,
}))
vi.mock("@/components/chat/sub-agent-overlay", () => ({
  SubAgentOverlay: () => null,
}))
vi.mock("./live-turn-stats", () => ({ LiveTurnStats: () => null }))
vi.mock("@/components/message/session-viewer-host", () => ({
  SessionViewerHost: ({ children }: { children: ReactNode }) => <>{children}</>,
}))
vi.mock("@/components/message/selection-action-bubble", () => ({
  SelectionActionBubble: () => null,
}))
vi.mock("@/components/message/use-transcript-known-invocations", () => ({
  useTranscriptKnownInvocations: () => null,
}))
vi.mock("@/hooks/use-model-labels", () => ({
  useModelLabels: () => (id: string | null | undefined) => id ?? null,
}))
vi.mock("@/hooks/use-appearance", () => ({
  useChatAnimationsEnabled: () => false,
}))
vi.mock("@/contexts/workspace-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/workspace-context")>()),
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => "page",
}))

import { ConversationJumper } from "./conversation-jumper"
import { MessageListView } from "./message-list-view"
import { useConversationJump } from "./use-conversation-jump"

const CID = 31
const MATCH = 7

const ended = (turnId: string): TurnSummary => ({
  turn_id: turnId,
  attempt: 1,
  stop_reason: "end_turn",
})
const reply = (id: string, turnId: string): Item =>
  replyItem(id, turnId, `Reply ${id}`, "completed")

// Three turns; the agent went on by itself in the second, so its reply is of
// one row with the first's.
const EARLY = {
  turns: [ended("t1"), ended("t2")],
  items: [
    userItem("u1", "t1", "Question u1"),
    reply("a1", "t1"),
    reply("a2", "t2"),
  ],
}
const LATE = {
  turns: [ended("t3")],
  items: [userItem("u3", "t3", "Question u3"), reply("a3", "t3")],
}
const WHOLE: TranscriptSnapshot = {
  seq: 1,
  turns: [...EARLY.turns, ...LATE.turns],
  items: [...EARLY.items, ...LATE.items],
  session: {},
}
/** Only the last turn is loaded, two are above it. */
const TAIL: TranscriptSnapshot = {
  seq: 1,
  ...LATE,
  older: { before: 2, prefix_hash: "h" },
  session: {},
}
const EARLIER_PAGE: TranscriptPage = { seq: 1, ...EARLY }

const PLACE_U1: ConversationPlace = { turn_index: 0, item_id: "u1" }
const PLACE_A1: ConversationPlace = { turn_index: 0, item_id: "a1" }
const PLACE_A2: ConversationPlace = { turn_index: 1, item_id: "a2" }
const PLACE_U3: ConversationPlace = { turn_index: 2, item_id: "u3" }

function seed(
  snapshot: TranscriptSnapshot | null,
  {
    connectionId = FIXTURE_CONNECTION,
    conversationId = CID,
    ...over
  }: Partial<ConversationRuntimeSession> & {
    connectionId?: string | null
    conversationId?: number
  } = {}
): void {
  seedRuntimeSessions(
    runtimeSession(conversationId, {
      dbConversationId: CID,
      transcript: snapshot && transcriptFromSnapshot(snapshot, connectionId),
      ...over,
    })
  )
}

function deferred<T>() {
  let resolve: (value: T) => void = () => {}
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

type ViewProps = Partial<ComponentProps<typeof MessageListView>>

const view = (props: ViewProps = {}) => (
  <MessageListView
    conversationId={CID}
    imageRoot={null}
    agentType="claude_code"
    availableCommands={[]}
    connStatus="connected"
    insightsInSidebar
    {...props}
  />
)
const page = (children: ReactNode) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    {children}
  </NextIntlClientProvider>
)

const ask = (target: JumpTarget, conversationId = CID) =>
  act(() => useConversationJumpStore.getState().request(conversationId, target))

/** Let `ms` pass a frame at a time, with what React does in between. */
async function pass(ms = 160): Promise<void> {
  for (let left = ms; left > 0; left -= 20) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20)
    })
  }
}

/** The rows that are highlighted in `root`. */
const highlighted = (root: ParentNode = document) =>
  Array.from(root.querySelectorAll("[data-jump-highlight]")).map((mark) =>
    mark.closest("[data-row]")?.getAttribute("data-row")
  )

function setDocumentVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: state,
  })
  document.dispatchEvent(new Event("visibilitychange"))
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.spyOn(console, "warn").mockImplementation(() => {})
  resetConversationRuntimeStore()
  useConversationJumpStore.setState({ jump: null })
  for (const mock of Object.values(api)) mock.mockReset()
  api.livePage.mockResolvedValue(EARLIER_PAGE)
  api.historyPage.mockResolvedValue(EARLIER_PAGE)
  api.history.mockRejectedValue(new Error("offline"))
  scrolledTo.length = 0
  short.times = 0
  placed.key = null
  thread.state.isAtBottom = true
  thread.scrollRef.current = document.createElement("div")
  thread.stopScroll.mockClear()
  thread.scrollToBottom.mockClear()
  for (const mock of Object.values(toast)) mock.mockClear()
})

afterEach(() => {
  cleanup()
  resetConversationRuntimeStore()
  delete (document as { visibilityState?: DocumentVisibilityState })
    .visibilityState
  vi.restoreAllMocks()
  vi.useRealTimers()
})

describe("a jump to a message a search found", () => {
  it("goes to a loaded one and highlights it for two seconds", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue(PLACE_U3)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()

    expect(api.locate.mock.calls).toEqual([[CID, MATCH, FIXTURE_CONNECTION]])
    expect(api.livePage).not.toHaveBeenCalled()
    expect(scrolledTo).toEqual(["user-u3"])
    expect(highlighted()).toEqual(["user-u3"])
    expect(useConversationJumpStore.getState().jump).toBeNull()

    await pass(1_600)
    expect(highlighted()).toEqual(["user-u3"])
    await pass(400)
    expect(highlighted()).toEqual([])
    expect(scrolledTo).toEqual(["user-u3"])
  })

  it("scrolls on when the rows on the way were not of the size they were taken for", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue(PLACE_U3)
    short.times = 2
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    await pass(1000)
    expect(scrolledTo).toEqual(["user-u3", "user-u3", "user-u3"])
    expect(highlighted()).toEqual(["user-u3"])
  })

  it("leaves the thread to a reader who moves it, however far it got", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue(PLACE_U3)
    short.times = Infinity
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    fireEvent.wheel(thread.scrollRef.current!)
    const until = scrolledTo.length
    await pass(1000)
    expect(scrolledTo).toHaveLength(until)
  })

  it.each([
    ["a press", () => fireEvent.pointerDown(screen.getByTestId("send"))],
    [
      "a key",
      () => fireEvent.keyDown(screen.getByTestId("send"), { key: "Enter" }),
    ],
  ])("is over with %s beside the thread", async (_what, act) => {
    seed(WHOLE)
    api.locate.mockResolvedValue(PLACE_U3)
    short.times = Infinity
    render(
      page(
        <>
          {view()}
          <button data-testid="send" />
        </>
      )
    )
    ask({ matchId: MATCH })
    await pass()
    act()
    const until = scrolledTo.length
    // What it leads to, as the message sent, takes the thread to its end.
    thread.state.isAtBottom = true
    await pass(1000)
    expect(scrolledTo).toHaveLength(until)
    expect(thread.state.isAtBottom).toBe(true)
  })

  it("stays with a reply that gets an earlier beginning", async () => {
    seed({
      seq: 1,
      turns: [EARLY.turns[1]!],
      items: [EARLY.items[2]!],
      older: { before: 1, prefix_hash: "h" },
      session: {},
    })
    api.locate.mockResolvedValue(PLACE_A2)
    api.livePage.mockResolvedValue({
      seq: 1,
      turns: [EARLY.turns[0]!],
      items: EARLY.items.slice(0, 2),
    } satisfies TranscriptPage)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass(80)
    expect(scrolledTo).toEqual(["assistant-a2"])

    await act(async () => {
      await useConversationRuntimeStore
        .getState()
        .actions.loadOlderTurnsThrough(CID, 0)
    })
    await pass(80)
    expect(scrolledTo).toEqual(["assistant-a2", "assistant-a1"])
  })

  it("pages in the turns down to an earlier one", async () => {
    seed(TAIL)
    api.locate.mockResolvedValue(PLACE_U1)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()

    expect(api.livePage).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u1"])
    expect(highlighted()).toEqual(["user-u1"])
  })

  it("goes to the reply a message is in the middle of", async () => {
    seed(TAIL)
    api.locate.mockResolvedValue(PLACE_A2)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()

    expect(scrolledTo).toEqual(["assistant-a1"])
    expect(highlighted()).toEqual(["assistant-a1"])
  })

  it("stays there while a reply is coming in", async () => {
    const running = (text: string) => replyItem("a4", "t4", text)
    seed({
      ...WHOLE,
      turns: [...WHOLE.turns!, { turn_id: "t4", attempt: 1 }],
      items: [
        ...WHOLE.items!,
        userItem("u4", "t4", "Question u4"),
        running("So"),
      ],
    })
    api.locate.mockResolvedValue(PLACE_U3)
    render(page(view({ connStatus: "prompting" })))
    ask({ matchId: MATCH })
    for (let batch = 1; batch <= 5; batch += 1) {
      act(() =>
        applyFixtureEvents(CID, {
          type: "item.upsert",
          item: running(`So ${"far ".repeat(batch)}`),
        })
      )
      await pass(40)
    }
    expect(scrolledTo).toEqual(["user-u3"])
    expect(thread.state.isAtBottom).toBe(false)

    // The scroll itself came to rest close enough to the end to follow it.
    thread.state.isAtBottom = true
    await pass(40)
    expect(thread.state.isAtBottom).toBe(false)

    // The reader goes down to the reply: that one is followed.
    await pass(400)
    thread.state.isAtBottom = true
    await pass(100)
    expect(thread.state.isAtBottom).toBe(true)
    expect(scrolledTo).toEqual(["user-u3"])
  })

  it("is taken by a tab that began as a draft", async () => {
    const draft = -5
    seed(WHOLE, { conversationId: draft })
    api.locate.mockResolvedValue(PLACE_U1)
    render(page(view({ conversationId: draft })))
    ask({ matchId: MATCH })
    await pass()

    expect(api.locate.mock.calls).toEqual([[CID, MATCH, FIXTURE_CONNECTION]])
    expect(scrolledTo).toEqual(["user-u1"])
  })

  it("is taken by the active one of two views, and by it alone", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue(PLACE_U1)
    const split = (active: "left" | "right") =>
      page(
        <>
          <section id="left">{view({ isActive: active === "left" })}</section>
          <section id="right">{view({ isActive: active === "right" })}</section>
        </>
      )
    const { container, rerender } = render(split("right"))
    ask({ matchId: MATCH })
    await pass()

    expect(api.locate).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u1"])
    expect(highlighted(container.querySelector("#left")!)).toEqual([])
    expect(highlighted(container.querySelector("#right")!)).toEqual(["user-u1"])

    rerender(split("left"))
    await pass()
    expect(api.locate).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u1"])
  })

  it("is not taken by a view that isn't the conversation's page", async () => {
    seed(WHOLE)
    render(page(view({ insightsInSidebar: false })))
    ask({ matchId: MATCH })
    await pass()
    expect(api.locate).not.toHaveBeenCalled()
    expect(useConversationJumpStore.getState().jump).not.toBeNull()
  })

  it("is taken by a view beside the conversations that is asked for it", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue(PLACE_U1)
    render(page(view({ insightsInSidebar: false, takesJumps: true })))
    ask({ matchId: MATCH })
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
  })

  it("gives way to the next one, whichever is located first", async () => {
    seed(WHOLE)
    const slow = deferred<ConversationPlace>()
    api.locate.mockReturnValueOnce(slow.promise).mockResolvedValueOnce(PLACE_U3)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass(40)
    ask({ matchId: MATCH + 1 })
    await pass()
    slow.resolve(PLACE_U1)
    await pass()

    expect(scrolledTo).toEqual(["user-u3"])
    expect(highlighted()).toEqual(["user-u3"])
  })

  it("gives way to one in another conversation", async () => {
    seed(WHOLE)
    const slow = deferred<ConversationPlace>()
    api.locate.mockReturnValue(slow.promise)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass(40)
    ask({ matchId: MATCH }, CID + 1)
    slow.resolve(PLACE_U1)
    await pass()
    expect(scrolledTo).toEqual([])
  })

  it("waits for the conversation to load", async () => {
    seed(null, { transcriptLoading: true })
    api.locate.mockResolvedValue(PLACE_U1)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(api.locate).not.toHaveBeenCalled()

    act(() =>
      useConversationRuntimeStore
        .getState()
        .actions.setTranscript(CID, transcriptFromSnapshot(WHOLE, null))
    )
    await pass()
    expect(api.locate.mock.calls).toEqual([[CID, MATCH, null]])
    expect(scrolledTo).toEqual(["user-u1"])
  })
})

describe("a jump while the agent's transcript replaces the history", () => {
  /** With a turn the history doesn't have, so nothing of that one stays. */
  const LATER = {
    ...TAIL,
    turns: [ended("t4")],
    items: [userItem("u4", "t4", "Question u4"), reply("a4", "t4")],
    older: { before: 3, prefix_hash: "h" },
  }
  const connect = (snapshot = TAIL) => {
    placed.key = null
    act(() =>
      useConversationRuntimeStore
        .getState()
        .actions.setTranscript(
          CID,
          transcriptFromSnapshot(snapshot, FIXTURE_CONNECTION)
        )
    )
  }

  it("locates the message again in the one that is shown", async () => {
    seed(WHOLE, { connectionId: null })
    const inHistory = deferred<ConversationPlace>()
    api.locate
      .mockReturnValueOnce(inHistory.promise)
      .mockResolvedValueOnce(PLACE_A1)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass(40)
    connect()
    inHistory.resolve(PLACE_U3)
    await pass()

    expect(api.locate.mock.calls).toEqual([
      [CID, MATCH, null],
      [CID, MATCH, FIXTURE_CONNECTION],
    ])
    expect(scrolledTo).toEqual(["assistant-a1"])
  })

  it("goes back to the message it had come to", async () => {
    seed(WHOLE, { connectionId: null })
    api.locate.mockResolvedValue(PLACE_U1)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
    // Its highlight is over by the time the agent is up.
    await pass(2_000)

    connect(LATER)
    await pass()
    expect(api.livePage).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u1", "user-u1"])
    expect(highlighted()).toEqual([])
  })

  it("says so when it can't go back to it", async () => {
    seed(WHOLE, { connectionId: null })
    api.locate
      .mockResolvedValueOnce(PLACE_U1)
      .mockRejectedValueOnce(new Error("offline"))
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(toast.error).not.toHaveBeenCalled()
    connect(LATER)
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
    expect(toast.error).toHaveBeenCalledTimes(1)
  })

  it("doesn't call a message gone that only has another name in it", async () => {
    seed(WHOLE, { connectionId: null })
    api.livePage.mockResolvedValue({
      seq: 1,
      turns: [ended("t1"), ended("t2"), ended("t3")],
      items: [userItem("live-u1", "t1", "Question u1")],
    })
    render(page(view()))
    ask({ place: PLACE_U1 })
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
    connect(LATER)
    await pass()
    expect(api.livePage).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u1"])
    expect(toast.warning).not.toHaveBeenCalled()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("leaves a reader alone who has moved on", async () => {
    seed(WHOLE, { connectionId: null })
    api.locate.mockResolvedValue(PLACE_U1)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    thread.scrollRef.current!.dispatchEvent(new Event("wheel"))

    connect()
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
    expect(api.locate).toHaveBeenCalledTimes(1)
  })
})

describe("a jump that is left behind", () => {
  it("is dropped with its tab off the screen", async () => {
    seed(WHOLE)
    const slow = deferred<ConversationPlace>()
    api.locate.mockReturnValue(slow.promise)
    const { rerender } = render(page(view()))
    ask({ matchId: MATCH })
    await pass(40)
    rerender(page(view({ isVisible: false, isActive: false })))
    slow.resolve(PLACE_U1)
    await pass()
    rerender(page(view()))
    await pass()
    expect(scrolledTo).toEqual([])
    expect(highlighted()).toEqual([])
  })

  it("is dropped with its view", async () => {
    seed(WHOLE)
    const slow = deferred<ConversationPlace>()
    api.locate.mockReturnValue(slow.promise)
    const { unmount } = render(page(view()))
    ask({ matchId: MATCH })
    await pass(40)
    unmount()
    slow.resolve(PLACE_U1)
    await pass()
    expect(scrolledTo).toEqual([])
    expect(toast.warning).not.toHaveBeenCalled()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("is given up for a message that is sent", async () => {
    seed(TAIL)
    api.locate.mockResolvedValue(PLACE_U1)
    const slow = deferred<TranscriptPage>()
    api.livePage.mockReturnValue(slow.promise)
    const { rerender } = render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(api.livePage).toHaveBeenCalledTimes(1)
    rerender(page(view({ sendSignal: 1 })))
    slow.resolve(EARLIER_PAGE)
    await pass()
    expect(scrolledTo).toEqual([])
    expect(thread.stopScroll).not.toHaveBeenCalled()

    // The next one is not.
    ask({ matchId: MATCH })
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
  })

  it("lands once a window that was hidden is back", async () => {
    seed(TAIL)
    const slow = deferred<ConversationPlace>()
    api.locate.mockReturnValue(slow.promise)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass(40)
    act(() => setDocumentVisibility("hidden"))
    slow.resolve(PLACE_U1)
    await pass()
    expect(scrolledTo).toEqual([])
    act(() => setDocumentVisibility("visible"))
    await pass()
    expect(scrolledTo).toEqual(["user-u1"])
  })
})

describe("a message that can't be reached", () => {
  it("is said to be gone when the search can't place it", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue(null)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()

    expect(toast.warning).toHaveBeenCalledTimes(1)
    expect(toast.error).not.toHaveBeenCalled()
    expect(thread.scrollToBottom).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual([])
  })

  it("is said to be gone when the thread hasn't got it", async () => {
    seed(WHOLE)
    api.locate.mockResolvedValue({ turn_index: 1, item_id: "a9" })
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(toast.warning).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual([])
  })

  it("can be tried again when its turns didn't load", async () => {
    seed(TAIL, { connectionId: null })
    api.locate.mockResolvedValue(PLACE_U1)
    api.historyPage.mockRejectedValueOnce(new Error("offline"))
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(toast.warning).not.toHaveBeenCalled()
    expect(toast.error).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual([])

    const [, options] = toast.error.mock.calls[0] as unknown as [
      string,
      { action: { onClick: () => void } },
    ]
    act(() => options.action.onClick())
    await pass()
    expect(toast.dismiss).toHaveBeenCalledWith("failed")
    expect(toast.error).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u1"])
  })

  it("can be tried again when it couldn't be located", async () => {
    seed(WHOLE)
    api.locate.mockRejectedValue(new Error("offline"))
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(toast.error).toHaveBeenCalledTimes(1)
    expect(toast.warning).not.toHaveBeenCalled()
  })

  it("is looked for in the history once its connection has ended", async () => {
    seed(WHOLE)
    api.locate
      .mockRejectedValueOnce({ code: "not_found", message: "no connection" })
      .mockResolvedValueOnce(PLACE_A1)
    api.history.mockResolvedValue(WHOLE)
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(api.locate.mock.calls).toEqual([
      [CID, MATCH, FIXTURE_CONNECTION],
      [CID, MATCH, null],
    ])
    expect(scrolledTo).toEqual(["assistant-a1"])
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("leaves a conversation that doesn't open to its own message", async () => {
    seed(null, { transcriptError: { unsupported: false, message: "no file" } })
    render(page(view()))
    ask({ matchId: MATCH })
    await pass()
    expect(api.locate).not.toHaveBeenCalled()
    expect(toast.warning).not.toHaveBeenCalled()
    expect(toast.error).not.toHaveBeenCalled()
  })
})

describe("a jump to a place that is known", () => {
  it("goes there without locating it", async () => {
    seed(TAIL)
    render(page(view()))
    ask({ place: PLACE_A1 })
    await pass()
    expect(api.locate).not.toHaveBeenCalled()
    expect(scrolledTo).toEqual(["assistant-a1"])
    expect(highlighted()).toEqual(["assistant-a1"])
  })

  it("can be made by the view itself", async () => {
    seed(WHOLE)
    const jumper = new ConversationJumper()
    const alignRow = vi.fn(() => true)
    const session = useConversationRuntimeStore
      .getState()
      .byConversationId.get(CID)!
    const options: Parameters<typeof useConversationJump>[1] = {
      conversationId: CID,
      dbConversationId: CID,
      takesRequests: false,
      active: true,
      shown: true,
      held: false,
      loaded: session.transcript!.loaded,
      timeline: [
        {
          key: "t1",
          turn: ended("t1"),
          items: [userItem("u1", "t1", "Question u1"), reply("a1", "t1")],
          live: false,
        },
      ],
      rows: [
        { key: "user-u1", group: { id: "u1" } },
        { key: "assistant-a1", group: { id: "a1" } },
      ],
      sendSignal: 0,
      scrollApiRef: {
        current: {
          scrollToIndex: () => {},
          alignRow,
          revealFromAbove: () => {},
        },
      },
    }
    const { result, unmount } = renderHook(
      () => useConversationJump(jumper, options),
      { wrapper: ({ children }) => page(children) }
    )
    act(() => result.current.goTo({ place: PLACE_A1 }))
    await pass()
    expect(alignRow).toHaveBeenLastCalledWith(1, 0)
    expect(jumper.read().highlightedKey).toBe("assistant-a1")

    // Below what lies over the thread's upper edge.
    unmount()
    const coverRef = {
      current: { offsetTop: 8, offsetHeight: 36 } as HTMLElement,
    }
    const { result: covered } = renderHook(
      () => useConversationJump(jumper, { ...options, coverRef }),
      { wrapper: ({ children }) => page(children) }
    )
    act(() => covered.current.goTo({ place: PLACE_U1 }))
    await pass()
    expect(alignRow).toHaveBeenLastCalledWith(0, 44)
  })
})

describe("the find bar of a conversation", () => {
  const pressFind = () =>
    fireEvent.keyDown(document.body, { key: "f", metaKey: true })

  it("leaves the thread where it is when it closes on the way", async () => {
    seed(TAIL)
    api.find.mockResolvedValue([{ place: PLACE_U1, role: "owner", count: 1 }])
    const slow = deferred<TranscriptPage>()
    api.livePage.mockReturnValue(slow.promise)
    render(page(view()))
    await pass()
    pressFind()
    const input = within(screen.getByRole("search")).getByRole("textbox")
    fireEvent.change(input, { target: { value: "question" } })
    await pass(300)
    expect(api.livePage).toHaveBeenCalledTimes(1)
    fireEvent.keyDown(input, { key: "Escape" })
    slow.resolve(EARLIER_PAGE)
    await pass()
    expect(scrolledTo).toEqual([])
    expect(thread.stopScroll).not.toHaveBeenCalled()
  })

  it("goes to a message above the loaded turns", async () => {
    seed(TAIL)
    api.find.mockResolvedValue([
      { place: PLACE_U1, role: "owner", count: 1 },
      { place: PLACE_U3, role: "owner", count: 1 },
    ])
    render(page(view()))
    await pass()
    listDrawn.mockClear()
    pressFind()
    const input = within(screen.getByRole("search")).getByRole("textbox")
    fireEvent.change(input, { target: { value: "question" } })
    await pass(100)
    // The thread is not drawn anew for the bar, or for what is typed in it.
    expect(listDrawn).not.toHaveBeenCalled()

    await pass(260)
    expect(api.find.mock.calls).toEqual([[CID, "question", FIXTURE_CONNECTION]])
    expect(scrolledTo).toEqual(["user-u3"])
    expect(api.livePage).not.toHaveBeenCalled()

    fireEvent.keyDown(input, { key: "Enter" })
    await pass()
    expect(api.livePage).toHaveBeenCalledTimes(1)
    expect(scrolledTo).toEqual(["user-u3", "user-u1"])
    expect(api.locate).not.toHaveBeenCalled()
  })

  it("is not in a view that isn't the conversation's page", () => {
    seed(WHOLE)
    render(page(view({ insightsInSidebar: false })))
    expect(pressFind()).toBe(true)
    expect(screen.queryByRole("search")).toBeNull()
  })
})
