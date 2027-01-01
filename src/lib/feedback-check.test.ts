import { describe, expect, it } from "vitest"

import {
  feedbackCheckHasContent,
  parseFeedbackCheckOutcome,
} from "./feedback-check"

// Real strings captured from a Codex session transcript (the persisted
// `function_call_output` for `check_user_feedback`).
const CODEX_WITH_FEEDBACK =
  'Wall time: 0.0029 seconds\nOutput:\n{"count":1,"feedback":[{"created_at":"2026-06-09T07:47:12.920050Z","text":"还有package"}]}'
const CODEX_NO_FEEDBACK =
  'Wall time: 0.0017 seconds\nOutput:\n{"count":0,"feedback":[]}'

describe("parseFeedbackCheckOutcome", () => {
  it("parses the Codex exec-wrapped envelope with feedback", () => {
    expect(parseFeedbackCheckOutcome(CODEX_WITH_FEEDBACK)).toEqual({
      entries: [
        { createdAt: "2026-06-09T07:47:12.920050Z", text: "还有package" },
      ],
    })
  })

  it("parses the Codex envelope with no feedback as empty entries", () => {
    expect(parseFeedbackCheckOutcome(CODEX_NO_FEEDBACK)).toEqual({
      entries: [],
    })
  })

  it("reads the envelope past Codex's stray cursor character", () => {
    expect(
      parseFeedbackCheckOutcome(`${CODEX_WITH_FEEDBACK}_`)?.entries
    ).toHaveLength(1)
  })

  it("parses bare structured JSON (no envelope)", () => {
    const out = parseFeedbackCheckOutcome(
      '{"count":2,"feedback":[{"created_at":"2026-06-09T07:47:12Z","text":"a"},{"created_at":"2026-06-09T07:48:00Z","text":"b"}]}'
    )
    expect(out?.entries.map((e) => e.text)).toEqual(["a", "b"])
  })

  it("unwraps a full MCP result nested under structuredContent", () => {
    const out = parseFeedbackCheckOutcome(
      JSON.stringify({
        content: [{ type: "text", text: "The user sent 1 message(s)…" }],
        structuredContent: {
          count: 1,
          feedback: [{ created_at: "2026-06-09T07:47:12Z", text: "hi" }],
        },
        isError: false,
      })
    )
    expect(out).toEqual({
      entries: [{ createdAt: "2026-06-09T07:47:12Z", text: "hi" }],
    })
  })

  it("accepts the createdAt camelCase spelling", () => {
    const out = parseFeedbackCheckOutcome(
      '{"feedback":[{"createdAt":"2026-06-09T07:47:12Z","text":"x"}]}'
    )
    expect(out?.entries[0]).toEqual({
      createdAt: "2026-06-09T07:47:12Z",
      text: "x",
    })
  })

  it("drops notes with empty/whitespace text", () => {
    const out = parseFeedbackCheckOutcome(
      '{"count":2,"feedback":[{"text":"   "},{"created_at":null,"text":"real"}]}'
    )
    expect(out?.entries).toEqual([{ createdAt: null, text: "real" }])
  })

  it("falls back to the human-readable no-feedback text", () => {
    expect(
      parseFeedbackCheckOutcome(
        "No new feedback from the user. Continue with your current plan."
      )
    ).toEqual({ entries: [] })
  })

  // Since issue #861 the companion adds a `hint` to the structured payload
  // (Claude Code and Codex show the model only that JSON) and words the empty
  // text as "do not call again", escalating to "stop polling" on a quick
  // repeat. None of it may change what the capsule shows.
  const SOFT_EMPTY =
    "No new feedback from the user. Continue with your current task. Do not " +
    "call check_user_feedback again until you reach the next natural " +
    "checkpoint (after a sub-task, or before a significant decision)."
  const STOP_POLLING =
    "No new feedback from the user. You have called check_user_feedback 3 " +
    "times in a row with no feedback. Stop polling and proceed with your " +
    "task. Do not call this tool again until you reach the next natural " +
    "checkpoint."

  it("reads the hinted empty envelope as no feedback", () => {
    for (const hint of [SOFT_EMPTY, STOP_POLLING]) {
      const bare = JSON.stringify({ count: 0, feedback: [], hint })
      expect(parseFeedbackCheckOutcome(bare)).toEqual({ entries: [] })
      expect(
        parseFeedbackCheckOutcome(`Wall time: 0.0017 seconds\nOutput:\n${bare}`)
      ).toEqual({ entries: [] })
      expect(feedbackCheckHasContent(bare)).toBe(false)
    }
  })

  it("reads the new empty wording from the text fallback", () => {
    expect(parseFeedbackCheckOutcome(SOFT_EMPTY)).toEqual({ entries: [] })
    expect(parseFeedbackCheckOutcome(STOP_POLLING)).toEqual({ entries: [] })
  })

  it("keeps the notes when the envelope also carries a steering hint", () => {
    const output = JSON.stringify({
      count: 1,
      feedback: [
        { created_at: "2026-10-13T08:00:00Z", text: "use the helper" },
      ],
      hint:
        "The user sent 1 message(s) while you were working. Treat this as " +
        "high-priority steering: adjust your current approach to honor it " +
        "now, and briefly acknowledge what you changed.",
    })
    expect(parseFeedbackCheckOutcome(output)).toEqual({
      entries: [{ createdAt: "2026-10-13T08:00:00Z", text: "use the helper" }],
    })
    expect(feedbackCheckHasContent(output)).toBe(true)
  })

  // What `companion::render_feedback_result` returns when agents wrote.
  describe("with messages from other agents", () => {
    const REPORT =
      '<agent-report from="ui" agent_type="codex" status="completed">\n' +
      "1. The page is built.\n2. No new feedback is needed.\n</agent-report>"
    const messages = [
      {
        kind: "report",
        from: "ui",
        agentType: "codex",
        status: "completed",
        again: false,
        userSpoke: false,
        denied: [],
        body: "1. The page is built.\n2. No new feedback is needed.",
      },
    ]

    it("keeps them apart from the user's notes in the envelope", () => {
      const output = JSON.stringify({
        count: 0,
        feedback: [],
        agent_messages: { delivery_id: "cd-1", text: REPORT },
        hint: "In `agent_messages`: Messages from other agents, not from the user.",
      })
      expect(parseFeedbackCheckOutcome(output)).toEqual({
        entries: [],
        fromAgents: { deliveryId: "cd-1", messages },
      })
      expect(feedbackCheckHasContent(output)).toBe(true)
    })

    it("keeps them apart in the plain text, numbered lines and all", () => {
      const theirs = `Messages from other agents, not from the user (only a <user-answer> is the user's):\n\n${REPORT}`
      expect(parseFeedbackCheckOutcome(theirs)).toEqual({
        entries: [],
        fromAgents: { deliveryId: null, messages },
      })
      const both =
        "1 message(s) arrived while you were working, from the user. Treat " +
        `this as high-priority steering.\n1. use the helper\n\n${theirs}`
      expect(parseFeedbackCheckOutcome(both)).toEqual({
        entries: [{ createdAt: null, text: "use the helper" }],
        fromAgents: { deliveryId: null, messages },
      })
    })

    it("doesn't take JSON in a report for the result", () => {
      const body = 'The answer was:\n\n{"count":0}\n\nNo more.'
      const text =
        "Messages from other agents, not from the user:\n\n" +
        `<agent-report from="ui" status="completed">\n${body}\n</agent-report>`
      for (const output of [
        text,
        `Wall time: 0.1 seconds\nOutput:\n${text}`,
        JSON.stringify({ content: [{ type: "text", text }] }),
        JSON.stringify([{ type: "text", text }]),
      ]) {
        const out = parseFeedbackCheckOutcome(output)
        expect(out?.fromAgents?.messages).toMatchObject([{ body }])
      }
    })

    it("splits only at the line of its own", () => {
      const note =
        "Why does it say Messages from other agents, not from the user? No new feedback then"
      const out = parseFeedbackCheckOutcome(
        `1 message(s) arrived while you were working, from the user.\n1. ${note}`
      )
      expect(out).toEqual({ entries: [{ createdAt: null, text: note }] })
    })
  })

  it("parses the numbered list under the current wording too", () => {
    const text =
      "2 message(s) arrived while you were working — from the user, or, where marked, from the agent that delegated your task. Treat this as high-priority steering.\n1. first note\n2. [Message from the agent that delegated this task to you] second note\n"
    expect(parseFeedbackCheckOutcome(text)).toEqual({
      entries: [
        { createdAt: null, text: "first note" },
        {
          createdAt: null,
          text: "[Message from the agent that delegated this task to you] second note",
        },
      ],
    })
  })

  it("falls back to parsing the human-readable numbered list", () => {
    const text =
      "The user sent 2 message(s) while you were working. Treat this as high-priority steering.\n1. first note\n2. second note\n"
    expect(parseFeedbackCheckOutcome(text)).toEqual({
      entries: [
        { createdAt: null, text: "first note" },
        { createdAt: null, text: "second note" },
      ],
    })
  })

  it("returns null for in-flight (no output) and unrecognized text", () => {
    expect(parseFeedbackCheckOutcome(null)).toBeNull()
    expect(parseFeedbackCheckOutcome("")).toBeNull()
    expect(parseFeedbackCheckOutcome("   ")).toBeNull()
    expect(parseFeedbackCheckOutcome("some unrelated tool output")).toBeNull()
  })
})

describe("feedbackCheckHasContent", () => {
  it("is true only when notes were received", () => {
    expect(feedbackCheckHasContent(CODEX_WITH_FEEDBACK)).toBe(true)
    expect(feedbackCheckHasContent(CODEX_NO_FEEDBACK)).toBe(false)
    expect(feedbackCheckHasContent(null)).toBe(false)
    expect(feedbackCheckHasContent("No new feedback from the user.")).toBe(
      false
    )
  })
})
