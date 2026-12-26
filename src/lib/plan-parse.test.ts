import { describe, expect, it } from "vitest"

import {
  antigravityUpdateStepsEntries,
  extractPlanMarkdown,
  isPlanLikeToolName,
  normalizePriority,
  normalizeStatus,
  parseTodosFromJson,
  planEntriesForToolCall,
} from "./plan-parse"

describe("normalizeStatus", () => {
  it("maps common synonyms to the canonical status", () => {
    expect(normalizeStatus("completed")).toBe("completed")
    expect(normalizeStatus("done")).toBe("completed")
    expect(normalizeStatus("in_progress")).toBe("in_progress")
    expect(normalizeStatus("in-progress")).toBe("in_progress")
    expect(normalizeStatus("running")).toBe("in_progress")
    expect(normalizeStatus("active")).toBe("in_progress")
    expect(normalizeStatus("pending")).toBe("pending")
    expect(normalizeStatus("whatever")).toBe("pending")
    expect(normalizeStatus(undefined)).toBe("pending")
  })
})

describe("normalizePriority", () => {
  it("maps to high/medium/low with medium as default", () => {
    expect(normalizePriority("high")).toBe("high")
    expect(normalizePriority("urgent")).toBe("high")
    expect(normalizePriority("low")).toBe("low")
    expect(normalizePriority("medium")).toBe("medium")
    expect(normalizePriority("nonsense")).toBe("medium")
    expect(normalizePriority(undefined)).toBe("medium")
  })
})

describe("isPlanLikeToolName", () => {
  it("recognizes TodoWrite (any casing/separator) and plan-named tools", () => {
    expect(isPlanLikeToolName("TodoWrite")).toBe(true)
    expect(isPlanLikeToolName("todo_write")).toBe(true)
    expect(isPlanLikeToolName("update_plan")).toBe(true)
    expect(isPlanLikeToolName("exit_plan_mode")).toBe(true)
  })

  it("recognizes Kimi Code's TodoList (separators stripped)", () => {
    expect(isPlanLikeToolName("TodoList")).toBe(true)
    expect(isPlanLikeToolName("todo_list")).toBe(true)
  })

  it("returns false for unrelated tools", () => {
    expect(isPlanLikeToolName("Bash")).toBe(false)
    expect(isPlanLikeToolName("read_file")).toBe(false)
  })
})

describe("extractPlanMarkdown", () => {
  it("reads the direct plan / Plan field", () => {
    expect(extractPlanMarkdown({ plan: "# Title\n- a" })).toBe("# Title\n- a")
    expect(extractPlanMarkdown({ Plan: "do x" })).toBe("do x")
  })

  it("reads one level into a rawInput / raw_input envelope", () => {
    expect(extractPlanMarkdown({ rawInput: { plan: "nested" } })).toBe("nested")
    expect(extractPlanMarkdown({ raw_input: { Plan: "nested2" } })).toBe(
      "nested2"
    )
  })

  it("returns null when there is no non-empty plan string", () => {
    expect(extractPlanMarkdown({})).toBeNull()
    expect(extractPlanMarkdown({ plan: "   " })).toBeNull()
    expect(extractPlanMarkdown({ plan: 42 })).toBeNull()
    expect(extractPlanMarkdown({ rawInput: { other: "x" } })).toBeNull()
  })
})

describe("parseTodosFromJson", () => {
  it("parses the `todos` array shape", () => {
    const input = JSON.stringify({
      todos: [
        { content: "Build the thing", status: "in_progress", priority: "high" },
        { content: "Ship it", status: "pending", priority: "low" },
      ],
    })
    expect(parseTodosFromJson(input)).toEqual([
      { content: "Build the thing", status: "in_progress", priority: "high" },
      { content: "Ship it", status: "pending", priority: "low" },
    ])
  })

  it("supports `entries` and `plan` array shapes", () => {
    expect(
      parseTodosFromJson(JSON.stringify({ entries: [{ content: "A" }] }))
    ).toEqual([{ content: "A", status: "pending", priority: "medium" }])
    expect(
      parseTodosFromJson(
        JSON.stringify({ plan: [{ step: "B", status: "done" }] })
      )
    ).toEqual([{ content: "B", status: "completed", priority: "medium" }])
  })

  it("derives content from step/title/name fallbacks and skips empty rows", () => {
    const input = JSON.stringify({
      todos: [{ title: "Titled" }, { name: "Named" }, { status: "pending" }],
    })
    expect(parseTodosFromJson(input)).toEqual([
      { content: "Titled", status: "pending", priority: "medium" },
      { content: "Named", status: "pending", priority: "medium" },
    ])
  })

  it("returns [] for invalid JSON or non-plan payloads", () => {
    expect(parseTodosFromJson("not json")).toEqual([])
    expect(parseTodosFromJson(JSON.stringify({ other: 1 }))).toEqual([])
    expect(parseTodosFromJson("")).toEqual([])
  })
})

describe("Antigravity update_steps", () => {
  const input = JSON.stringify({
    steps: [
      { status: "in_progress", title: "Launch research subagents" },
      { status: "pending", title: "Collect and synthesize findings" },
      { status: "done", title: "Plan" },
    ],
  })

  it("converts in history exactly when it does live", () => {
    expect(isPlanLikeToolName("update_steps")).toBe(true)
    expect(
      planEntriesForToolCall("update_steps", input).map((e) => e.status)
    ).toEqual(["in_progress", "pending", "completed"])
    // Only its own `steps` list counts, as live.
    expect(
      planEntriesForToolCall(
        "update_steps",
        JSON.stringify({ steps: [], todos: [{ content: "A" }] })
      )
    ).toEqual([])
    // Other plan tools keep their own lists; `steps` is not one of them.
    expect(parseTodosFromJson(input)).toEqual([])
    expect(
      planEntriesForToolCall(
        "TodoWrite",
        JSON.stringify({ todos: [{ content: "A" }] })
      )
    ).toHaveLength(1)
  })

  it("reads the live call only under its own name, with a non-empty list", () => {
    expect(antigravityUpdateStepsEntries("update_steps", input)).toHaveLength(3)
    expect(antigravityUpdateStepsEntries("Run update_steps", input)).toBeNull()
    expect(antigravityUpdateStepsEntries("other", input)).toBeNull()
    expect(
      antigravityUpdateStepsEntries("update_steps", '{"steps":[]}')
    ).toBeNull()
    expect(antigravityUpdateStepsEntries("update_steps", "not json")).toBeNull()
  })
})
