import { describe, expect, it } from "vitest"

import type { AgentRequest, FormField, Item } from "@/lib/agent-contract"
import {
  acceptAnswer,
  approvalRequestOf,
  approvalView,
  declineAnswer,
  formAnswer,
  formDraftOf,
  freeTextAnswer,
  hasRejectOption,
  isFreeTextQuestion,
  optionAnswer,
  questionRequestAnswer,
  questionStateOf,
  requestCardKind,
  toolCallItemOf,
  toolCallSummary,
  toolPreview,
  vocabularyOptions,
  type ApprovalRequest,
  type QuestionRequest,
} from "@/lib/permission-request"

const common = { request_id: "req-1", response_route: "live" } as const

function approval(overrides: Partial<ApprovalRequest> = {}): ApprovalRequest {
  return {
    ...common,
    type: "approval",
    subject: "tool",
    title: "Run command?",
    options: [
      {
        option_id: "allow",
        label: "Allow once",
        intent: { action: "allow", scope: "once" },
      },
      {
        option_id: "always",
        label: "Always allow",
        intent: { action: "allow", scope: "always" },
      },
      {
        option_id: "deny",
        label: "Deny",
        intent: { action: "reject", scope: "once" },
      },
    ],
    ...overrides,
  } as ApprovalRequest
}

function question(
  overrides: Partial<QuestionRequest["questions"][number]> = {}
): QuestionRequest {
  return {
    ...common,
    type: "question",
    questions: [
      {
        id: "q1",
        question: "Which database?",
        header: "DB",
        multi_select: false,
        options: [
          { label: "Postgres", description: "" },
          { label: "SQLite", description: "" },
        ],
        ...overrides,
      },
    ],
  }
}

function toolCall(overrides: Partial<Item> = {}): Item {
  return {
    id: "call-1",
    status: "pending",
    type: "tool_call",
    name: "Bash",
    canonical: "shell",
    ...overrides,
  } as Item
}

describe("requestCardKind", () => {
  it.each<[string, AgentRequest, string]>([
    ["a tool approval", approval(), "approval"],
    ["a plan approval", approval({ subject: "plan" }), "plan"],
    [
      "a workspace-trust approval",
      approval({ subject: "workspace_trust" }),
      "approval",
    ],
    ["a hooks approval", approval({ subject: "hooks" }), "approval"],
    [
      "an MCP-servers approval",
      approval({ subject: "mcp_servers" }),
      "approval",
    ],
    [
      "an external-imports approval",
      approval({ subject: "external_imports" }),
      "approval",
    ],
    ["an unknown subject", approval({ subject: "unknown" }), "approval"],
    ["a question set", question(), "question"],
    [
      "a question set with no questions",
      { ...question(), questions: [] },
      "unknown",
    ],
    [
      "a form",
      { ...common, type: "form", message: "Details", fields: [] },
      "form",
    ],
    [
      "a link",
      { ...common, type: "url", message: "Sign in", url: "https://x.test" },
      "url",
    ],
    ["an unknown request", { ...common, type: "unknown" }, "unknown"],
  ])("%s → %s card", (_name, request, kind) => {
    expect(requestCardKind(request)).toBe(kind)
  })
})

describe("approvalView", () => {
  it("keeps the agent's options in its own order, accenting all but rejections", () => {
    const view = approvalView(approval())
    expect(view.options.map((o) => [o.optionId, o.emphasized])).toEqual([
      ["allow", true],
      ["always", true],
      ["deny", false],
    ])
    expect(view.options[2]).toMatchObject({ action: "reject", scope: "once" })
    expect(hasRejectOption(view)).toBe(true)
  })

  it("reads an option without an intent as no rejection", () => {
    const view = approvalView(
      approval({ options: [{ option_id: "ok", label: "OK" }] })
    )
    expect(view.options[0]).toMatchObject({ action: null, emphasized: true })
    // No rejection of its own: the card adds a decline.
    expect(hasRejectOption(view)).toBe(false)
  })

  it("carries the subject, title, detail, path and entries Rust provides", () => {
    const view = approvalView(
      approval({
        subject: "hooks",
        title: "Hooks need review",
        detail: "These run on every prompt.",
        path: "/repo/.claude/settings.json",
        entries: ["PreToolUse: ./check.sh", " ", "Stop: notify"],
        options: [],
      })
    )
    expect(view).toMatchObject({
      subject: "hooks",
      title: "Hooks need review",
      detail: "These run on every prompt.",
      path: "/repo/.claude/settings.json",
      entries: ["PreToolUse: ./check.sh", "Stop: notify"],
    })
  })

  it("leaves blank fields out", () => {
    const view = approvalView(approval({ detail: "  ", path: "" }))
    expect(view.detail).toBeNull()
    expect(view.path).toBeNull()
    expect(view.entries).toEqual([])
  })

  it("writes out the direction controls in what it shows, not in what it answers", () => {
    const view = approvalView(
      approval({
        title: "Run rm \u202etxt.exe",
        path: "/repo/\u202etxt.exe",
        entries: ["hook \u2069"],
        options: [
          {
            option_id: "id\u202e",
            label: "Allow `rm \u202etxt.exe`",
            description: "Allow \u200f",
            intent: { action: "allow", scope: "once" },
          },
        ],
      })
    )
    expect(view).toMatchObject({
      title: "Run rm \\u202etxt.exe",
      path: "/repo/\\u202etxt.exe",
      entries: ["hook \\u2069"],
    })
    expect(view.options[0]).toMatchObject({
      optionId: "id\u202e",
      label: "Allow `rm \\u202etxt.exe`",
      description: "Allow \\u200f",
    })
  })

  it("names a plan option's target mode", () => {
    const view = approvalView(
      approval({
        subject: "plan",
        options: [
          {
            option_id: "auto",
            label: "Yes, auto-accept edits",
            target_mode: "acceptEdits",
            intent: { action: "allow", scope: "session" },
          },
        ],
      })
    )
    expect(view.options[0].targetMode).toBe("acceptEdits")
  })
})

describe("vocabularyOptions", () => {
  it("spells each intent the way the agent-label vocabulary matches it", () => {
    const view = approvalView(
      approval({
        options: [
          {
            option_id: "allow-once",
            label: "允许一次",
            intent: { action: "allow", scope: "once" },
          },
          {
            option_id: "reject-always",
            label: "Never",
            intent: { action: "reject", scope: "always" },
          },
          { option_id: "x", label: "X" },
        ],
      })
    )
    expect(vocabularyOptions(view.options)).toEqual([
      { option_id: "allow-once", name: "允许一次", kind: "allow_once" },
      { option_id: "reject-always", name: "Never", kind: "reject_always" },
      { option_id: "x", name: "X", kind: "" },
    ])
  })

  it("hands on the value an option's label names", () => {
    const view = approvalView(
      approval({
        options: [
          { option_id: "host", label: "Allow a.test", subject: "a.test" },
          { option_id: "blank", label: "Allow", subject: " " },
        ],
      })
    )
    expect(vocabularyOptions(view.options)).toEqual([
      {
        option_id: "host",
        name: "Allow a.test",
        kind: "",
        meta: { subject: "a.test" },
      },
      { option_id: "blank", name: "Allow", kind: "" },
    ])
  })
})

describe("toolPreview", () => {
  it("is null without a tool call item", () => {
    expect(toolPreview(null)).toBeNull()
    expect(
      toolPreview({
        id: "m",
        status: "completed",
        type: "assistant_text",
        text: "hi",
      })
    ).toBeNull()
  })

  it("shows a shell call's command and working directory", () => {
    const preview = toolPreview(
      toolCall({ input: { command: "pnpm test", cwd: "/repo" } } as never)
    )
    expect(preview).toMatchObject({ command: "pnpm test", cwd: "/repo" })
    expect(preview?.inputFields).toEqual([])
    expect(preview?.json).toBeNull()
  })

  it("writes out the direction controls of the call", () => {
    const name = "\u202etxt.exe"
    const shown = "\\u202etxt.exe"
    expect(
      toolPreview(
        toolCall({ input: { command: `rm ${name}`, cwd: name } } as never)
      )
    ).toMatchObject({ command: `rm ${shown}`, cwd: shown })
    const changed = toolPreview(
      toolCall({
        changes: [
          { op: "update", path: name, old: "a", new: "b" },
          { op: "delete", path: name },
        ],
      } as never)
    )
    expect(changed?.diff).toContain(`+++ ${shown}`)
    expect(changed?.fileOps[0].path).toBe(shown)
    const other = toolPreview(
      toolCall({ canonical: "other", input: { file: name } } as never)
    )
    expect(other?.inputFields[0].value).toBe(shown)
    expect(other?.json).toContain(shown)
  })

  it("joins an argv", () => {
    expect(
      toolPreview(toolCall({ input: { argv: ["ls", "-la"] } } as never))
        ?.command
    ).toBe("ls -la")
  })

  it("diffs a file change and counts its lines", () => {
    const preview = toolPreview(
      toolCall({
        name: "Edit",
        canonical: "edit",
        changes: [
          { op: "update", path: "a.ts", old: "one\ntwo\n", new: "one\n2\n" },
        ],
      } as never)
    )
    expect(preview?.diff).toContain("--- a.ts")
    expect(preview?.diff).toContain("-two")
    expect(preview?.diff).toContain("+2")
    expect(preview).toMatchObject({ additions: 1, deletions: 1, paths: [] })
  })

  it("uses the agent's own unified diff and hunks as they are", () => {
    const preview = toolPreview(
      toolCall({
        canonical: "edit",
        changes: [
          {
            op: "update",
            path: "b.ts",
            hunks: [
              {
                old_start: 3,
                old_lines: 1,
                new_start: 3,
                new_lines: 1,
                lines: ["-old", "+new"],
              },
            ],
          },
        ],
      } as never)
    )
    expect(preview?.diff).toContain("@@ -3,1 +3,1 @@")
    expect(preview).toMatchObject({ additions: 1, deletions: 1 })
  })

  it("names a change with nothing to diff by its operation", () => {
    const preview = toolPreview(
      toolCall({
        canonical: "write",
        changes: [{ op: "delete", path: "gone.ts" }],
        locations: [{ path: "gone.ts" }, { path: "other.ts" }],
      } as never)
    )
    expect(preview?.diff).toBeNull()
    expect(preview?.fileOps).toEqual([
      { op: "delete", path: "gone.ts", fromPath: null },
    ])
    // The other files it touches, the changed one not twice.
    expect(preview?.paths).toEqual(["other.ts"])
  })

  it("keeps the arguments of a path-only edit whose input has the text", () => {
    const preview = toolPreview(
      toolCall({
        name: "Edit",
        canonical: "edit",
        input: { file_path: "a.ts", new_string: "const a = 2" },
        changes: [{ op: "update", path: "a.ts" }],
      } as never)
    )
    expect(preview?.diff).toBeNull()
    expect(preview?.fileOps).toEqual([
      { op: "update", path: "a.ts", fromPath: null },
    ])
    expect(preview?.inputFields).toEqual([
      { path: ["file_path"], value: "a.ts", multiline: false },
      { path: ["new_string"], value: "const a = 2", multiline: false },
    ])
    expect(preview?.json).toContain('"new_string": "const a = 2"')
  })

  // A diffed update must not hide a delete (or a move) riding along in the
  // same call: those are listed with their operation beside the diff.
  it("lists a path-only delete and move beside the diff of an update", () => {
    const preview = toolPreview(
      toolCall({
        name: "apply_patch",
        canonical: "edit",
        changes: [
          { op: "update", path: "a.ts", old: "one\n", new: "two\n" },
          { op: "delete", path: "src/keep-me.ts" },
          { op: "move", path: "new/b.ts", from_path: "old/b.ts" },
        ],
      } as never)
    )
    expect(preview?.diff).toContain("--- a.ts")
    expect(preview?.diff).not.toContain("keep-me")
    expect(preview?.fileOps).toEqual([
      { op: "delete", path: "src/keep-me.ts", fromPath: null },
      { op: "move", path: "new/b.ts", fromPath: "old/b.ts" },
    ])
    expect(preview).toMatchObject({ additions: 1, deletions: 1, paths: [] })
  })

  it("shows the page or the search a web call reaches", () => {
    expect(
      toolPreview(
        toolCall({
          canonical: "web_fetch",
          input: { url: "https://example.com" },
        } as never)
      )?.url
    ).toBe("https://example.com")
    expect(
      toolPreview(
        toolCall({
          canonical: "web_search",
          input: { query: "codeg" },
        } as never)
      )?.query
    ).toBe("codeg")
  })

  it("lists an MCP call's arguments field by field, the JSON beside them", () => {
    const preview = toolPreview(
      toolCall({
        name: "mcp__srv__create",
        canonical: "mcp",
        input: { title: "Bug", body: "line 1\nline 2", meta: { tag: "x" } },
      } as never)
    )
    expect(preview?.command).toBeNull()
    expect(preview?.inputFields).toEqual([
      { path: ["title"], value: "Bug", multiline: false },
      { path: ["body"], value: "line 1\nline 2", multiline: true },
      { path: ["meta", "tag"], value: "x", multiline: false },
    ])
    expect(preview?.json).toContain('"title": "Bug"')
  })
})

describe("answers", () => {
  it("picks an option by its native id, with feedback only when given", () => {
    expect(optionAnswer("allow")).toEqual({
      type: "option",
      option_id: "allow",
    })
    expect(optionAnswer("deny", "  use a branch  ")).toEqual({
      type: "option",
      option_id: "deny",
      feedback: "use a branch",
    })
  })

  it("declines, with the feedback when there is some", () => {
    expect(declineAnswer()).toEqual({ type: "decline" })
    expect(declineAnswer("   ")).toEqual({ type: "decline" })
    expect(declineAnswer("split step 2")).toEqual({
      type: "decline",
      feedback: "split step 2",
    })
  })

  it("accepts a link", () => {
    expect(acceptAnswer()).toEqual({ type: "accept" })
  })
})

describe("questions", () => {
  it("hands the multiple-choice card the request's own set", () => {
    const request = question()
    expect(questionStateOf(request)).toMatchObject({
      question_id: "req-1",
      questions: request.questions,
    })
  })

  it("answers each question with its labels, a typed Other among them", () => {
    expect(
      questionRequestAnswer({
        declined: false,
        answers: [
          { questionId: "q1", labels: ["Postgres"] },
          { questionId: "q2", labels: ["A", "my own words"] },
        ],
      })
    ).toEqual({
      type: "answers",
      answers: [
        { question_id: "q1", labels: ["Postgres"] },
        { question_id: "q2", labels: ["A", "my own words"] },
      ],
    })
  })

  it("declines a skipped set", () => {
    expect(questionRequestAnswer({ declined: true, answers: [] })).toEqual({
      type: "decline",
    })
  })

  it("tells the single free-text question from the rest", () => {
    expect(isFreeTextQuestion(question({ options: [] }))).toBe(true)
    expect(isFreeTextQuestion(question())).toBe(false)
    // A secret is typed into the masked input of the multiple-choice card.
    expect(isFreeTextQuestion(question({ options: [], is_secret: true }))).toBe(
      false
    )
    const two = question({ options: [] })
    two.questions.push({ ...two.questions[0], id: "q2" })
    expect(isFreeTextQuestion(two)).toBe(false)
  })

  it("answers the free-text question with the typed text", () => {
    expect(freeTextAnswer(question({ options: [] }), "Postgres 17")).toEqual({
      type: "answers",
      answers: [{ question_id: "q1", labels: ["Postgres 17"] }],
    })
  })
})

describe("forms", () => {
  const fields: FormField[] = [
    {
      key: "name",
      title: "Name",
      type: "text",
      required: true,
      max_length: 5,
    },
    { key: "age", type: "number", integer: true, minimum: 0, maximum: 150 },
    { key: "ok", type: "boolean", default: true },
    {
      key: "color",
      type: "choice",
      choices: [{ value: "red" }, { value: "blue" }],
      default: "red",
    },
    {
      key: "tags",
      type: "choices",
      choices: [{ value: "a" }, { value: "b" }, { value: "c" }],
      max_items: 2,
    },
  ]

  it("opens with each field's default", () => {
    expect(formDraftOf(fields)).toEqual({
      name: "",
      age: "",
      ok: true,
      color: "red",
      tags: [],
    })
  })

  it("answers the values by key, leaving empty optional fields out", () => {
    const draft = { ...formDraftOf(fields), name: "Ada", age: "36" }
    expect(formAnswer(fields, draft)).toEqual({
      answer: {
        type: "form",
        values: { name: "Ada", age: 36, ok: true, color: "red" },
      },
      errors: null,
    })
  })

  it("says what keeps a field from going", () => {
    const result = formAnswer(fields, {
      ...formDraftOf(fields),
      age: "1.5",
      tags: ["a", "b", "c"],
    })
    expect(result.answer).toBeNull()
    expect(result.errors).toEqual({
      name: "required",
      age: "integer",
      tags: "tooMany",
    })
    expect(
      formAnswer(fields, { ...formDraftOf(fields), name: "Adalbert" }).errors
    ).toEqual({ name: "tooLong" })
    expect(
      formAnswer(fields, { ...formDraftOf(fields), name: "A", age: "200" })
        .errors
    ).toEqual({ age: "tooLarge" })
    expect(
      formAnswer(fields, { ...formDraftOf(fields), name: "A", age: "x" }).errors
    ).toEqual({ age: "number" })
  })

  it("sends a date and time with seconds and the local offset", () => {
    const when: FormField[] = [
      { key: "at", type: "text", format: "date-time", required: true },
    ]
    const sent = (at: string) => {
      const { answer } = formAnswer(when, { at })
      return answer?.type === "form" ? answer.values.at : undefined
    }
    const at = sent("2026-12-29T14:30")
    expect(at).toMatch(/^2026-12-29T14:30:00[+-]\d{2}:\d{2}$/)
    expect(new Date(String(at))).toEqual(new Date(2026, 11, 29, 14, 30))
    expect(formAnswer(when, { at: "" }).errors).toEqual({ at: "required" })

    // A default is shown in local time, and is the same instant when sent.
    const instant = "2026-12-29T14:30:15Z"
    const draft = formDraftOf([
      { key: "at", type: "text", format: "date-time", default: instant },
    ])
    expect(draft.at).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:15$/)
    expect(new Date(String(sent(String(draft.at))))).toEqual(new Date(instant))
  })

  it("leaves out an optional multi-choice left empty, whatever its minimum", () => {
    const picks: FormField[] = [
      {
        key: "picks",
        type: "choices",
        choices: [{ value: "a" }, { value: "b" }, { value: "c" }],
        min_items: 2,
      },
    ]
    expect(formAnswer(picks, { picks: [] })).toEqual({
      answer: { type: "form", values: {} },
      errors: null,
    })
    // An empty value is no pick.
    expect(formAnswer(picks, { picks: [""] }).errors).toBeNull()
    // Something picked is held to the minimum.
    expect(formAnswer(picks, { picks: ["a"] }).errors).toEqual({
      picks: "tooFew",
    })
    expect(formAnswer(picks, { picks: ["a", "", "b"] })).toEqual({
      answer: { type: "form", values: { picks: ["a", "b"] } },
      errors: null,
    })
  })
})

describe("a tool call handed over whole", () => {
  it("summarises a transcript tool-call item", () => {
    const call = toolCall({
      title: "Run the tests",
      input: { command: "pnpm test" },
    } as never)
    expect(toolCallItemOf(call)).toBe(call)
    expect(toolCallSummary(call)).toEqual({
      title: "Run the tests",
      command: "pnpm test",
      additions: 0,
      deletions: 0,
    })
  })

  it("counts an edit's change", () => {
    const summary = toolCallSummary(
      toolCall({
        name: "Edit",
        canonical: "edit",
        changes: [
          { op: "update", path: "a.ts", old: "one\ntwo\n", new: "one\n2\n" },
        ],
      } as never)
    )
    expect(summary).toMatchObject({ additions: 1, deletions: 1 })
  })

  it("shows only the title of anything else", () => {
    const raw = { title: "Bash", rawInput: { command: "ls" } }
    expect(toolCallItemOf(raw)).toBeNull()
    expect(toolCallSummary(raw)).toEqual({
      title: "Bash",
      command: null,
      additions: 0,
      deletions: 0,
    })
    expect(toolCallSummary(null).title).toBeNull()
  })

  it("stands a copied request up as an approval with intents", () => {
    const request = approvalRequestOf({
      requestId: "req-5",
      toolCall: { title: "Run the tests" },
      options: [
        { option_id: "allow", name: "Allow", kind: "allow_once" },
        { option_id: "always", name: "Always", kind: "allow_always" },
        { option_id: "reject", name: "Reject", kind: "reject_once" },
        { option_id: "odd", name: "Odd", kind: "something" },
      ],
    })
    expect(request).toMatchObject({
      request_id: "req-5",
      type: "approval",
      subject: "tool",
      title: "Run the tests",
    })
    expect(request.options).toEqual([
      {
        option_id: "allow",
        label: "Allow",
        intent: { action: "allow", scope: "once" },
      },
      {
        option_id: "always",
        label: "Always",
        intent: { action: "allow", scope: "always" },
      },
      {
        option_id: "reject",
        label: "Reject",
        intent: { action: "reject", scope: "once" },
      },
      { option_id: "odd", label: "Odd" },
    ])
  })

  it("keeps the value a copied option's label names", () => {
    const request = approvalRequestOf({
      requestId: "req-5",
      toolCall: { title: "Fetch" },
      options: [
        {
          option_id: "host",
          name: "Allow a.test",
          kind: "allow_always",
          meta: { subject: "a.test", targetMode: null },
        },
        {
          option_id: "odd",
          name: "Odd",
          kind: "allow_always",
          meta: { subject: 7 },
        },
      ],
    })
    expect(request.options.map((option) => option.subject)).toEqual([
      "a.test",
      undefined,
    ])
  })
})
