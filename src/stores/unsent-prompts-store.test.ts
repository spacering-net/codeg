import { beforeEach, describe, expect, it } from "vitest"

import type {
  Item,
  TranscriptSnapshot,
  TurnSummary,
} from "@/lib/agent-contract"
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
  deliveryOfFailedSend,
  latestTurnOf,
  noteSentPrompt,
  removeUnsentPrompt,
  resetUnsentPrompts,
  selectSent,
  selectUnsent,
  sentPromptVerdict,
  transcriptHoldsPrompt,
  useUnsentPromptsStore,
} from "./unsent-prompts-store"

const draft: PromptDraft = {
  blocks: [{ type: "text", text: "fix it" }],
  displayText: "fix it",
}
const OP = "op-1"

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

function show(turns: TurnSummary[], items: Item[] = []): void {
  const snapshot: TranscriptSnapshot = { seq: 1, turns, items, session: {} }
  runtime().actions.setTranscript(5, transcriptFromSnapshot(snapshot, "conn-1"))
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

beforeEach(() => {
  resetUnsentPrompts()
  resetConversationRuntimeStore()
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
