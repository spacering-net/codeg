import { describe, expect, it } from "vitest"

import type { AgentRequest, ConversationStop } from "@/lib/agent-contract"
import type { BlockingPrompts } from "@/lib/blocking-prompts"
import {
  buildAttentionIndex,
  EMPTY_ATTENTION_INDEX,
  sameAttentionIndex,
  withStops,
  withUnanswered,
} from "@/lib/conversation-attention"

const PERMISSION: AgentRequest = {
  request_id: "r",
  response_route: "live",
  type: "approval",
  subject: "tool",
  title: "Run bash",
  options: [],
}
const QUESTION: AgentRequest = {
  request_id: "q",
  response_route: "live",
  type: "question",
  questions: [
    {
      id: "q",
      question: "Which DB?",
      header: "DB",
      multi_select: false,
      options: [],
    },
  ],
}
const PLAN: AgentRequest = {
  request_id: "p",
  response_route: "live",
  type: "approval",
  subject: "plan",
  title: "Plan",
  detail: "1. go",
  options: [],
}

function prompts(overrides: Partial<BlockingPrompts>): BlockingPrompts {
  return {
    conversationId: null,
    requests: [],
    permission: null,
    queued: 0,
    question: null,
    plan: null,
    form: null,
    ids: [],
    ...overrides,
  }
}

describe("buildAttentionIndex", () => {
  it("returns the shared empty index when nothing is parked", () => {
    // Allocating on every dispatch would churn every sidebar subscriber.
    expect(buildAttentionIndex([])).toBe(EMPTY_ATTENTION_INDEX)
    expect(buildAttentionIndex([{ conversationId: 1, prompts: null }])).toBe(
      EMPTY_ATTENTION_INDEX
    )
  })

  it("marks a conversation with the prompt it waits on", () => {
    const index = buildAttentionIndex([
      { conversationId: 7, prompts: prompts({ permission: PERMISSION }) },
    ])
    expect(index.get(7)).toBe("permission")
    expect(index.size).toBe(1)
  })

  it("skips a connection that serves no persisted row", () => {
    // A draft's first turn, and a delegated sub-agent, both have no row the
    // sidebar lists — there is nothing to mark.
    const index = buildAttentionIndex([
      { conversationId: null, prompts: prompts({ permission: PERMISSION }) },
      {
        conversationId: undefined,
        prompts: prompts({ question: QUESTION }),
      },
      // A client-side draft key: never a real row id.
      { conversationId: -9, prompts: prompts({ plan: PLAN }) },
      { conversationId: 0, prompts: prompts({ plan: PLAN }) },
    ])
    expect(index).toBe(EMPTY_ATTENTION_INDEX)
  })

  it("keeps the strongest block when two connections serve one conversation", () => {
    // An owner and a viewer can both hold the same conversation, as can a stale
    // entry the idle sweep has not reclaimed. Reporting either is honest; the
    // harder block is the more useful of the two.
    const index = buildAttentionIndex([
      { conversationId: 4, prompts: prompts({ plan: PLAN }) },
      { conversationId: 4, prompts: prompts({ question: QUESTION }) },
      { conversationId: 4, prompts: prompts({ permission: PERMISSION }) },
    ])
    expect(index.get(4)).toBe("permission")
    expect(index.size).toBe(1)
  })

  it("does not downgrade a mark from a later connection", () => {
    const index = buildAttentionIndex([
      { conversationId: 4, prompts: prompts({ permission: PERMISSION }) },
      { conversationId: 4, prompts: prompts({ plan: PLAN }) },
    ])
    expect(index.get(4)).toBe("permission")
  })

  it("marks every parked conversation, and only those", () => {
    const index = buildAttentionIndex([
      { conversationId: 1, prompts: prompts({ permission: PERMISSION }) },
      { conversationId: 2, prompts: null },
      { conversationId: 3, prompts: prompts({ question: QUESTION }) },
    ])
    expect([...index.keys()].sort()).toEqual([1, 3])
  })
})

describe("withStops", () => {
  const stop = (
    conversationId: number,
    phase: ConversationStop["phase"]
  ): Record<number, ConversationStop> => ({
    [conversationId]: {
      conversation_id: conversationId,
      attempt_id: "a1",
      instance: "codex@work",
      reason: "usage_limit",
      phase,
    },
  })

  it("marks a stopped conversation that asks, with no connection known", () => {
    const index = withStops(null, stop(3, "asking"))
    expect(index && [...index]).toEqual([[3, "source"]])
  })

  it("leaves out one that waits by itself, or goes on already", () => {
    const stops = { ...stop(3, "waiting"), ...stop(4, "taken") }
    expect(withStops(EMPTY_ATTENTION_INDEX, stops)).toBe(EMPTY_ATTENTION_INDEX)
    expect(withStops(null, stops)).toBeNull()
  })

  it("keeps the marks of the agents' own requests", () => {
    const requests = buildAttentionIndex([
      { conversationId: 1, prompts: prompts({ plan: PLAN }) },
      { conversationId: 3, prompts: prompts({ question: QUESTION }) },
    ])
    const index = withStops(requests, {
      ...stop(3, "asking"),
      ...stop(5, "asking"),
    })
    expect(index?.get(1)).toBe("plan")
    expect(index?.get(3)).toBe("question")
    expect(index?.get(5)).toBe("source")
  })
})

describe("withUnanswered", () => {
  it("leaves the index alone while every question is answered", () => {
    expect(withUnanswered(null, new Set())).toBeNull()
    expect(withUnanswered(EMPTY_ATTENTION_INDEX, new Set())).toBe(
      EMPTY_ATTENTION_INDEX
    )
  })

  it("marks a conversation open nowhere, and keeps the marks there are", () => {
    const requests = buildAttentionIndex([
      { conversationId: 1, prompts: prompts({ permission: PERMISSION }) },
    ])
    const index = withUnanswered(requests, new Set([1, 6]))
    expect(index?.get(1)).toBe("permission")
    expect(index?.get(6)).toBe("question")
  })
})

describe("sameAttentionIndex", () => {
  it("treats one identity as unchanged, and a different mark as changed", () => {
    const a = buildAttentionIndex([
      { conversationId: 1, prompts: prompts({ permission: PERMISSION }) },
    ])
    expect(sameAttentionIndex(a, a)).toBe(true)
    expect(
      sameAttentionIndex(
        a,
        buildAttentionIndex([
          { conversationId: 1, prompts: prompts({ permission: PERMISSION }) },
        ])
      )
    ).toBe(true)
    // Same conversation, harder prompt: the kind changed even though the key set
    // did not — a key-set comparison alone would report "no change" and the row
    // would keep the stale mark.
    expect(
      sameAttentionIndex(
        a,
        buildAttentionIndex([
          { conversationId: 1, prompts: prompts({ question: QUESTION }) },
        ])
      )
    ).toBe(false)
  })

  it("sees an added or removed mark", () => {
    const one = buildAttentionIndex([
      { conversationId: 1, prompts: prompts({ permission: PERMISSION }) },
    ])
    const two = buildAttentionIndex([
      { conversationId: 1, prompts: prompts({ permission: PERMISSION }) },
      { conversationId: 2, prompts: prompts({ permission: PERMISSION }) },
    ])
    expect(sameAttentionIndex(one, two)).toBe(false)
    expect(sameAttentionIndex(two, one)).toBe(false)
    expect(sameAttentionIndex(one, EMPTY_ATTENTION_INDEX)).toBe(false)
  })
})
