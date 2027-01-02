import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  Item,
  TranscriptSnapshot,
  TurnSummary,
} from "@/lib/agent-contract"
import { acpPromptsSent } from "@/lib/api"
import { DeliveryUnknownError } from "@/lib/prompt-delivery"
import type { MessageTurn, PromptDraft } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"

import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "./conversation-source-store"
import {
  addUnsentPrompt,
  askAboutPrompt,
  deliveryOfFailedSend,
  deliveryOnRecord,
  forgetPrompts,
  hasUnansweredPrompt,
  latestTurnOf,
  noteSentPrompt,
  removeUnsentPrompt,
  resetUnsentPrompts,
  selectSent,
  selectUnsent,
  sentPromptVerdict,
  setQueueAside,
  setQueuedPrompts,
  settleSentPrompt,
  stopSending,
  transcriptHoldsPrompt,
  updateSentPrompt,
  useUnsentPromptsStore,
  type UnsentPrompt,
} from "./unsent-prompts-store"

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  acpPromptsSent: vi.fn(),
}))

const draft: PromptDraft = {
  blocks: [{ type: "text", text: "fix it" }],
  displayText: "fix it",
}
const OP = "op-1"
const asked = vi.mocked(acpPromptsSent)

const store = () => useUnsentPromptsStore.getState()
const runtime = () => useConversationRuntimeStore.getState()
const session = () => runtime().byConversationId.get(5)

const FAILED: TurnSummary = {
  turn_id: "t2",
  attempt: 1,
  stop_reason: "error",
  failure: { class: "transport", message: "the agent closed the connection" },
}

function userMessage(turnId: string, opId?: string): Item {
  return {
    id: `u-${turnId}`,
    turn_id: turnId,
    status: "completed",
    type: "user_message",
    source: "prompt",
    content: [{ type: "text", text: "fix it" }],
    ...(opId ? { op_id: opId } : {}),
  }
}

function show(
  turns: TurnSummary[],
  items: Item[] = [],
  connection = "conn-1"
): void {
  const snapshot: TranscriptSnapshot = { seq: 1, turns, items, session: {} }
  runtime().actions.setTranscript(
    5,
    transcriptFromSnapshot(snapshot, connection)
  )
}

function sendOptimistic(): void {
  const turn: MessageTurn = {
    id: OP,
    role: "user",
    blocks: [{ type: "text", text: "fix it" }],
    timestamp: "2026-12-24T10:00:00Z",
  }
  runtime().actions.appendOptimisticTurn(5, turn, OP)
}

/** What this page stored for the conversation. */
function stored(): { savedAt: number; rows: UnsentPrompt[] }[] {
  return Object.keys(localStorage)
    .filter((key) => key.startsWith("codeg:queue:"))
    .map((key) => JSON.parse(localStorage.getItem(key) ?? ""))
}

beforeEach(() => {
  asked.mockReset()
  resetUnsentPrompts()
  resetConversationRuntimeStore()
  localStorage.clear()
})

afterEach(() => {
  vi.useRealTimers()
})

describe("deliveryOfFailedSend", () => {
  it.each<[string, unknown, boolean, string]>([
    ["never went out", new TypeError("fetch failed"), false, "not_sent"],
    [
      "refused by the backend",
      { code: "task_execution_failed", message: "attachment gone" },
      true,
      "not_sent",
    ],
    [
      "turned down by a proxy",
      { code: "network_error", message: "HTTP 413" },
      true,
      "not_sent",
    ],
    [
      "turned down by a remote computer's proxy",
      { code: "network_error", message: "Remote returned HTTP 413" },
      true,
      "not_sent",
    ],
    [
      "failed behind a proxy",
      { code: "network_error", message: "HTTP 502" },
      true,
      "unconfirmed",
    ],
    ["got no answer", new TypeError("Failed to fetch"), true, "unconfirmed"],
    [
      "timed out",
      Object.assign(new Error("signal timed out"), { name: "TimeoutError" }),
      true,
      "unconfirmed",
    ],
    ["failed in the app", new Error("payload too large"), true, "not_sent"],
    ["nobody can say", new DeliveryUnknownError(), true, "unknown"],
  ])("a send that %s", (_what, error, dispatched, delivery) => {
    expect(deliveryOfFailedSend(error, dispatched)).toBe(delivery)
  })
})

describe("sentPromptVerdict", () => {
  const sent = { opId: OP, afterTurn: "t1" }
  const DONE: TurnSummary = {
    turn_id: "t1",
    attempt: 1,
    stop_reason: "end_turn",
  }

  it("waits while nothing newer than the message has ended", () => {
    expect(sentPromptVerdict(undefined, sent)).toBe("waiting")
    sendOptimistic()
    expect(sentPromptVerdict(session(), sent)).toBe("waiting")
    show([DONE])
    expect(sentPromptVerdict(session(), sent)).toBe("waiting")
    show([DONE, { turn_id: "t2", attempt: 1 }])
    expect(sentPromptVerdict(session(), sent)).toBe("waiting")
  })

  it("is settled once the transcript holds it", () => {
    sendOptimistic()
    show([DONE, { turn_id: "t2", attempt: 1 }], [userMessage("t2", OP)])
    expect(sentPromptVerdict(session(), sent)).toBe("settled")
    expect(transcriptHoldsPrompt(session(), OP)).toBe(true)
    expect(latestTurnOf(session())).toBe("t2")
  })

  it("is the failure of the turn it started when that turn lacks it", () => {
    sendOptimistic()
    show([DONE, FAILED])
    expect(sentPromptVerdict(session(), sent)).toEqual({
      reason: "the agent closed the connection",
    })
  })

  it("is out when its turn was stopped before the agent took it", () => {
    sendOptimistic()
    const stopped: TurnSummary = {
      turn_id: "t2",
      attempt: 1,
      stop_reason: "cancelled",
    }
    show([DONE, stopped])
    expect(sentPromptVerdict(session(), sent)).toEqual({ reason: null })
    // Another prompt's turn.
    show([DONE, stopped], [userMessage("t2")])
    expect(sentPromptVerdict(session(), sent)).toBe("waiting")
  })

  it("waits for the answer, also in a conversation that was opened anew", () => {
    show([DONE])
    const onItsWay = { ...sent, sentAt: Date.now() }
    expect(sentPromptVerdict(session(), onItsWay)).toBe("waiting")
    expect(sentPromptVerdict(session(), { ...sent, starting: true })).toBe(
      "waiting"
    )
    expect(sentPromptVerdict(session(), { ...onItsWay, admitted: true })).toBe(
      "settled"
    )
    // Nobody can be asked about it.
    expect(sentPromptVerdict(session(), sent)).toBe("settled")
  })

  it("doesn't take other failures for its own", () => {
    sendOptimistic()
    // The turn holds a message: it is the reply that failed.
    show([DONE, FAILED], [userMessage("t2")])
    expect(sentPromptVerdict(session(), sent)).toBe("waiting")
    // The failure was there before the message went.
    show([FAILED])
    expect(sentPromptVerdict(session(), { opId: OP, afterTurn: "t2" })).toBe(
      "waiting"
    )
    // One the agent started by itself.
    show([DONE, { ...FAILED, origin: "agent" }])
    expect(sentPromptVerdict(session(), sent)).toBe("waiting")
  })

  it("is open until the turn that has it went well, where there is a record", () => {
    const recorded = { ...sent, sentAt: Date.now() }
    const has = [userMessage("t2", OP)]
    sendOptimistic()
    show([DONE, { turn_id: "t2", attempt: 1 }], has)
    expect(sentPromptVerdict(session(), recorded)).toBe("waiting")
    show([DONE, FAILED], has)
    expect(sentPromptVerdict(session(), recorded)).toEqual({
      reason: "the agent closed the connection",
    })
    // Nobody could be asked whether the agent took it.
    expect(sentPromptVerdict(session(), sent)).toBe("settled")
    show([DONE, { turn_id: "t2", attempt: 1, stop_reason: "end_turn" }], has)
    expect(sentPromptVerdict(session(), recorded)).toBe("settled")
  })

  it("has moved when it went out and the conversation has another connection", () => {
    const recorded = { ...sent, sentAt: Date.now(), connectionId: "conn-1" }
    sendOptimistic()
    show([DONE], [], "conn-2")
    // It is still being asked about.
    expect(sentPromptVerdict(session(), recorded)).toBe("waiting")
    const admitted = { ...recorded, admitted: true }
    expect(sentPromptVerdict(session(), admitted)).toBe("moved")
    show([DONE, { turn_id: "t2", attempt: 1 }], [], "conn-2")
    expect(sentPromptVerdict(session(), admitted)).toBe("waiting")
    show([DONE], [], "conn-1")
    expect(sentPromptVerdict(session(), admitted)).toBe("waiting")

    // The last message there is one from before, or the history's copy of it.
    show([DONE], [userMessage("t1")], "conn-2")
    expect(
      sentPromptVerdict(session(), { ...admitted, afterMessage: "u-t1" })
    ).toBe("moved")
    expect(
      sentPromptVerdict(session(), { ...admitted, afterMessage: "u-t0" })
    ).toBe("recorded")
  })
})

describe("a message on its way", () => {
  const sent = { opId: OP, draft, modeId: null, afterTurn: null }

  it("is stored from before it goes until it is settled", () => {
    noteSentPrompt(5, { ...sent, starting: true })
    expect(stored()).toMatchObject([
      { rows: [{ opId: OP, draft, delivery: "not_sent" }] },
    ])
    expect(hasUnansweredPrompt(5)).toBe(false)
    const sentAt = Date.now()
    noteSentPrompt(5, { ...sent, sentAt })
    expect(stored()).toMatchObject([
      { rows: [{ opId: OP, draft, delivery: "unconfirmed", sentAt }] },
    ])
    expect(hasUnansweredPrompt(5)).toBe(true)
    updateSentPrompt(5, OP, { admitted: true })
    expect(hasUnansweredPrompt(5)).toBe(false)
    expect(stored()).toHaveLength(1)
    settleSentPrompt(5, OP)
    expect(stored()).toEqual([])
  })

  it("keeps the time it first went, however often the list is saved", () => {
    vi.useFakeTimers({ toFake: ["Date"] })
    const sentAt = Date.now()
    noteSentPrompt(5, { ...sent, sentAt })
    const later = sentAt + 60 * 60 * 1000
    vi.setSystemTime(later)
    noteSentPrompt(5, { ...sent, opId: "op-2", sentAt: later })
    expect(stored()).toMatchObject([
      {
        savedAt: later,
        rows: [
          { opId: OP, sentAt },
          { opId: "op-2", sentAt: later },
        ],
      },
    ])
  })

  it("isn't stored when nobody could be asked about it, or it comes back anyway", () => {
    noteSentPrompt(5, { ...sent, sentAt: Date.now() })
    updateSentPrompt(5, OP, { sentAt: undefined })
    expect(stored()).toEqual([])
    expect(hasUnansweredPrompt(5)).toBe(false)
    noteSentPrompt(5, { ...sent, sentAt: Date.now(), unstored: true })
    expect(stored()).toEqual([])
    expect(hasUnansweredPrompt(5)).toBe(true)
  })

  it("is stored once, with its first id, when it is queued again", () => {
    const before = { opId: OP, sentAt: Date.now() }
    noteSentPrompt(5, { ...sent, ...before })
    setQueuedPrompts(5, [{ id: "row", draft, modeId: null, sent: before }])
    expect(stored()).toHaveLength(1)
    expect(stored()[0].rows).toMatchObject([
      { ...before, delivery: "unconfirmed" },
    ])
    expect(stored()[0].rows[0]).not.toHaveProperty("asking")
  })
})

describe("the end of a send", () => {
  const send = (news: { admitted?: boolean; starting?: boolean } = {}) => {
    const sending = new AbortController()
    noteSentPrompt(5, {
      opId: OP,
      draft,
      modeId: null,
      afterTurn: null,
      sentAt: news.starting ? undefined : Date.now(),
      sending,
      ...news,
    })
    return sending.signal
  }
  const failed = () =>
    addUnsentPrompt(5, {
      opId: OP,
      draft,
      modeId: null,
      delivery: "not_sent",
      reason: null,
    })

  it.each<[string, () => void]>([
    ["is settled", () => settleSentPrompt(5, OP)],
    ["is listed", failed],
    ["loses its last tab", () => setQueueAside(5)],
    ["is deleted", () => forgetPrompts(5)],
  ])("comes when the message, or its conversation, %s", (_what, end) => {
    const signal = send()
    updateSentPrompt(5, OP, { silent: true })
    expect(signal.aborted).toBe(false)
    end()
    expect(signal.aborted).toBe(true)
  })

  it("comes with Stop for one that is out without an answer", () => {
    const signal = send()
    stopSending(5)
    expect(signal.aborted).toBe(true)
    // It is still to be settled.
    expect(selectSent(store(), 5)).toHaveLength(1)

    for (const news of [{ admitted: true }, { starting: true }]) {
      const other = send(news)
      stopSending(5)
      expect(other.aborted).toBe(false)
    }
  })

  it("leaves nothing of one whose conversation is deleted", () => {
    send()
    forgetPrompts(5)
    failed()
    expect(selectUnsent(store(), 5)).toEqual([])
    expect(stored()).toEqual([])
  })

  it("leaves the message to be asked about when its tab closed", () => {
    send()
    setQueueAside(5)
    expect(selectSent(store(), 5)).toEqual([])
    expect(selectUnsent(store(), 5)).toMatchObject([
      { opId: OP, delivery: "unconfirmed", asking: true },
    ])
    expect(stored()).toMatchObject([{ rows: [{ opId: OP, draft }] }])
  })

  it("doesn't come with the tab for one that was admitted", () => {
    const signal = send({ admitted: true })
    setQueueAside(5)
    expect(signal.aborted).toBe(false)
    expect(selectUnsent(store(), 5)).toEqual([])
  })
})

describe("the server's record", () => {
  it("is asked again while the message is being sent", async () => {
    vi.useFakeTimers()
    asked
      .mockResolvedValueOnce({ [OP]: "sending" })
      .mockResolvedValueOnce({ [OP]: "sent" })
    const known = deliveryOnRecord(OP)
    await vi.advanceTimersByTimeAsync(0)
    expect(asked).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(3_000)
    expect(await known).toBe("sent")
    expect(asked).toHaveBeenCalledTimes(2)
  })

  it("is asked once at a time, and not again when it can't be had", async () => {
    const list = () =>
      addUnsentPrompt(5, {
        opId: OP,
        draft,
        modeId: null,
        delivery: "unconfirmed",
        sentAt: Date.now(),
        asking: true,
        reason: null,
      })
    list()
    asked.mockRejectedValueOnce(new Error("Unknown command: acp_prompts_sent"))
    const first = askAboutPrompt(5, OP)
    expect(await askAboutPrompt(5, OP)).toBeNull()
    expect(await first).toBe("unconfirmed")
    expect(await askAboutPrompt(5, OP)).toBeNull()
    expect(asked).toHaveBeenCalledTimes(1)
    // It is shown as it is.
    expect(selectUnsent(store(), 5)).toMatchObject([
      { delivery: "unconfirmed", asking: false },
    ])

    list()
    asked.mockResolvedValueOnce({ [OP]: "notSent" })
    expect(await askAboutPrompt(5, OP)).toBe("not_sent")
    expect(selectUnsent(store(), 5)).toMatchObject([{ delivery: "not_sent" }])
  })
})

describe("the lists", () => {
  it("keep the agent a message was sent to, whichever is picked by the time it fails", () => {
    const on = (instance: string) =>
      useConversationSourceStore.setState({
        sources: { 5: { conversation_id: 5, instance } },
      })
    const sent = { opId: OP, draft, modeId: "plan" }
    on("codex")
    noteSentPrompt(5, { ...sent, afterTurn: null })
    on("claude_code")
    addUnsentPrompt(5, { ...sent, delivery: "not_sent", reason: null })
    expect(selectUnsent(store(), 5)).toMatchObject([{ agent: "codex" }])
    // One that never went out: the one the composer is on.
    addUnsentPrompt(5, {
      ...sent,
      opId: "op-2",
      delivery: "not_sent",
      reason: null,
    })
    expect(selectUnsent(store(), 5)[1]).toMatchObject({ agent: "claude_code" })
    resetConversationSourcesForTest()
  })

  it("moves a message from sent to not sent, per conversation", () => {
    noteSentPrompt(5, { opId: OP, draft, modeId: null, afterTurn: null })
    expect(selectSent(store(), 5)).toHaveLength(1)
    addUnsentPrompt(5, {
      opId: OP,
      draft,
      modeId: null,
      delivery: "not_sent",
      reason: null,
    })
    expect(selectSent(store(), 5)).toHaveLength(0)
    expect(selectUnsent(store(), 5).map((p) => p.opId)).toEqual([OP])
    expect(selectUnsent(store(), 6)).toHaveLength(0)
    expect(selectUnsent(store(), null)).toHaveLength(0)
    removeUnsentPrompt(5, OP)
    expect(store().unsent).toEqual({})
  })
})
