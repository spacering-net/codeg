import { describe, expect, it } from "vitest"

import type { AgentRequest } from "@/lib/agent-contract"
import {
  awaitingItemId,
  blockingPromptKind,
  blockingPrompts,
} from "@/lib/blocking-prompts"

const common = { response_route: "live" } as const

const PERMISSION: AgentRequest = {
  ...common,
  request_id: "req-1",
  item_id: "call-1",
  type: "approval",
  subject: "tool",
  title: "Run command?",
  options: [],
}
const QUESTION: AgentRequest = {
  ...common,
  request_id: "q-1",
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
  ...common,
  request_id: "plan-1",
  type: "approval",
  subject: "plan",
  title: "Plan",
  detail: "1. migrate",
  options: [],
}
const FORM: AgentRequest = {
  ...common,
  request_id: "form-1",
  type: "form",
  message: "Details",
  fields: [],
}
const UNKNOWN: AgentRequest = { ...common, request_id: "u-1", type: "unknown" }

describe("blockingPrompts", () => {
  it("is null for a conversation waiting on nobody, or none at all", () => {
    expect(blockingPrompts(undefined)).toBeNull()
    expect(blockingPrompts(null)).toBeNull()
    expect(blockingPrompts([])).toBeNull()
  })

  it("names each decision by its own id, so only a new decision brings a new one", () => {
    const first = blockingPrompts([PERMISSION])
    expect(first?.permission).toBe(PERMISSION)
    expect(first?.ids).toEqual(["request:req-1"])
    expect(
      blockingPrompts([{ ...PERMISSION, request_id: "req-2" }])?.ids
    ).toEqual(["request:req-2"])

    const all = blockingPrompts([PERMISSION, QUESTION, PLAN, FORM], 7)
    expect(all).toMatchObject({
      conversationId: 7,
      permission: PERMISSION,
      question: QUESTION,
      plan: PLAN,
      form: FORM,
      queued: 0,
    })
    expect(all?.ids).toEqual([
      "request:req-1",
      "request:q-1",
      "request:plan-1",
      "request:form-1",
    ])
  })

  it("shows the oldest approval and counts the rest behind it", () => {
    const second: AgentRequest = { ...PERMISSION, request_id: "req-2" }
    const prompts = blockingPrompts([PERMISSION, second, UNKNOWN])
    expect(prompts?.permission).toBe(PERMISSION)
    expect(prompts?.queued).toBe(2)
    // Every one of them is still a decision asked for.
    expect(prompts?.requests).toHaveLength(3)
  })

  it("puts a request it can't show where it can be declined", () => {
    expect(blockingPrompts([UNKNOWN])?.permission).toBe(UNKNOWN)
    // A question set with no questions asks nothing a card can show, but the
    // request is still open: it gets the decline-only card.
    const empty: AgentRequest = {
      ...common,
      request_id: "q-2",
      type: "question",
      questions: [],
    }
    expect(blockingPrompts([empty])?.permission).toBe(empty)
  })

  it("keeps a request that outlives its turn", () => {
    const background: AgentRequest = { ...PERMISSION, outlives_turn: true }
    expect(blockingPrompts([background])?.permission).toBe(background)
  })
})

describe("awaitingItemId", () => {
  it("is the tool call the shown approval is about", () => {
    expect(awaitingItemId(blockingPrompts([PERMISSION]))).toBe("call-1")
    expect(awaitingItemId(blockingPrompts([QUESTION]))).toBeNull()
    expect(awaitingItemId(null)).toBeNull()
  })
})

describe("blockingPromptKind", () => {
  it("is null when nothing waits on the user", () => {
    expect(blockingPromptKind(null)).toBeNull()
    expect(blockingPromptKind(undefined)).toBeNull()
    expect(blockingPromptKind(blockingPrompts([]))).toBeNull()
  })

  it("names each of the three prompts", () => {
    expect(blockingPromptKind(blockingPrompts([PERMISSION]))).toBe("permission")
    expect(blockingPromptKind(blockingPrompts([QUESTION]))).toBe("question")
    expect(blockingPromptKind(blockingPrompts([PLAN]))).toBe("plan")
    // A form or a link asks the user something, as a question does.
    expect(blockingPromptKind(blockingPrompts([FORM]))).toBe("question")
  })

  it("collapses several open at once to the hardest block", () => {
    // A badge shows one mark; a permission dialog is the one the user cannot
    // miss, so it wins over a question, which wins over a plan.
    expect(
      blockingPromptKind(blockingPrompts([PLAN, QUESTION, PERMISSION]))
    ).toBe("permission")
    expect(blockingPromptKind(blockingPrompts([PLAN, QUESTION]))).toBe(
      "question"
    )
  })
})
