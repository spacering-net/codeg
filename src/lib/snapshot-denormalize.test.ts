import { describe, expect, it } from "vitest"

import { parseStatusReports } from "@/lib/delegation-status"
import { denormalizeSnapshot } from "@/lib/snapshot-denormalize"
import type { LiveSessionSnapshot, ToolCallState } from "@/lib/types"

function baseSnapshot(
  overrides: Partial<LiveSessionSnapshot> = {}
): LiveSessionSnapshot {
  return {
    connection_id: "conn-1",
    conversation_id: null,
    folder_id: null,
    status: "connected",
    external_id: null,
    live_message: null,
    active_tool_calls: [],
    pending_permission: null,
    modes: null,
    current_mode: null,
    config_options: null,
    prompt_capabilities: null,
    usage: null,
    fork_supported: false,
    available_commands: [],
    selectors_ready: false,
    event_seq: 0,
    ...overrides,
  }
}

describe("denormalizeSnapshot — active_delegations", () => {
  it("carries active_delegations through to the patch", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({
        active_delegations: [
          {
            parent_tool_use_id: "pt-1",
            child_connection_id: "c1",
            child_conversation_id: 9,
            agent_type: "codex",
          },
        ],
      })
    )
    expect(patch.activeDelegations).toHaveLength(1)
    expect(patch.activeDelegations[0].parent_tool_use_id).toBe("pt-1")
    expect(patch.activeDelegations[0].child_conversation_id).toBe(9)
  })

  it("defaults activeDelegations to [] when the field is absent (older server payload)", () => {
    const snap = baseSnapshot()
    // Older server payloads omit the field entirely.
    delete (snap as { active_delegations?: unknown }).active_delegations
    const patch = denormalizeSnapshot(snap)
    expect(patch.activeDelegations).toEqual([])
  })

  // Every running delegation, card or not: the parent's busy signal.
  it("carries delegated_children, defaulting to [] when absent", () => {
    expect(
      denormalizeSnapshot(baseSnapshot({ delegated_children: ["c1", "c2"] }))
        .delegatedChildren
    ).toEqual(["c1", "c2"])
    expect(denormalizeSnapshot(baseSnapshot()).delegatedChildren).toEqual([])
  })
})

describe("denormalizeSnapshot — usage report", () => {
  it("carries the report the session's own login draws on", () => {
    expect(
      denormalizeSnapshot(baseSnapshot({ usage_report_id: "claude:work" }))
        .usageReportId
    ).toBe("claude:work")
  })

  it("is null when the server omitted it (no binding, or an older server)", () => {
    expect(denormalizeSnapshot(baseSnapshot()).usageReportId).toBeNull()
  })
})

describe("denormalizeSnapshot — hasPrompted", () => {
  it("is false for a connection no prompt has linked yet", () => {
    // A new conversation's draft, or a reopened one before its first prompt:
    // the backend binds `conversation_id` at the first prompt, not at connect.
    expect(denormalizeSnapshot(baseSnapshot()).hasPrompted).toBe(false)
  })

  it("is true once a prompt has linked the connection to its row", () => {
    expect(
      denormalizeSnapshot(baseSnapshot({ conversation_id: 42 })).hasPrompted
    ).toBe(true)
  })

  it("is true mid-turn, linked or not", () => {
    expect(
      denormalizeSnapshot(baseSnapshot({ status: "prompting" })).hasPrompted
    ).toBe(true)
  })
})

describe("denormalizeSnapshot — subagent attribution on live blocks", () => {
  it("forwards parent_tool_use_id onto text/thinking, absent field stays undefined", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({
        status: "prompting",
        live_message: {
          id: "lm-1",
          role: "assistant",
          started_at: "2026-07-28T00:00:00Z",
          content: [
            { kind: "text", text: "main" },
            { kind: "text", text: "sub", parent_tool_use_id: "toolu_p" },
            {
              kind: "thinking",
              text: "sub think",
              parent_tool_use_id: "toolu_p",
            },
          ],
        },
      })
    )
    const content = patch.liveMessage?.content ?? []
    expect(content).toHaveLength(3)
    expect(content[0]).toMatchObject({ type: "text", text: "main" })
    expect(
      content[0]?.type === "text" ? content[0].parentToolUseId : "SET"
    ).toBeUndefined()
    expect(content[1]).toMatchObject({
      type: "text",
      text: "sub",
      parentToolUseId: "toolu_p",
    })
    expect(content[2]).toMatchObject({
      type: "thinking",
      text: "sub think",
      parentToolUseId: "toolu_p",
    })
  })
})

describe("denormalizeSnapshot — config staleness", () => {
  it("carries config_stale / config_stale_kind into the patch", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({ config_stale: true, config_stale_kind: "model_provider" })
    )
    expect(patch.configStale).toBe(true)
    expect(patch.configStaleKind).toBe("model_provider")
  })

  it("defaults to not-stale when the fields are absent (older server payload)", () => {
    const snap = baseSnapshot()
    delete (snap as { config_stale?: unknown }).config_stale
    delete (snap as { config_stale_kind?: unknown }).config_stale_kind
    const patch = denormalizeSnapshot(snap)
    expect(patch.configStale).toBe(false)
    expect(patch.configStaleKind).toBeNull()
  })
})

describe("denormalizeSnapshot — failed turn", () => {
  // A snapshot taken between the turn's terminal failure and `TurnComplete`
  // (an attach, a reconnect) closes the turn on the same failure line the
  // watching clients drew from the event.
  it("hydrates the failure line the backend kept, as the agent's words", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({
        status: "prompting",
        live_message: {
          id: "lm-1",
          role: "assistant",
          started_at: "2026-11-24T00:00:00Z",
          content: [{ kind: "text", text: "Let me look." }],
          turn_error: "Not eligible.",
        },
      })
    )
    expect(patch.liveMessage?.content).toEqual([
      { type: "text", text: "Let me look.", parentToolUseId: undefined },
      { type: "turn_error", message: "Not eligible.", fromAgent: true },
    ])
  })
})

describe("denormalizeSnapshot — live message between turns", () => {
  const outOfTurn = {
    id: "lm-bg",
    role: "assistant" as const,
    started_at: "2026-12-08T00:18:36Z",
    content: [{ kind: "text" as const, text: "The tests passed." }],
  }

  // What Claude Code streams in a turn it opened on its own (a background
  // task's result) reaches the backend's live message while the connection
  // reads `connected`. Hydrated, a read-only viewer took it for the reply of
  // the round in progress and showed only those steps.
  it("drops what the agent streamed out of turn", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({ status: "connected", live_message: outOfTurn })
    )
    expect(patch.liveMessage).toBeNull()
  })

  it("keeps the reply of a turn in flight", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({ status: "prompting", live_message: outOfTurn })
    )
    expect(patch.liveMessage?.content).toEqual([
      { type: "text", text: "The tests passed.", parentToolUseId: undefined },
    ])
  })
})

describe("denormalizeSnapshot — tool call raw output", () => {
  function snapshotWithOutput(
    output: ToolCallState["output"]
  ): LiveSessionSnapshot {
    return baseSnapshot({
      status: "prompting",
      live_message: {
        id: "lm-1",
        role: "assistant",
        started_at: "2026-08-19T00:00:00Z",
        content: [{ kind: "tool_call_ref", tool_call_id: "tc-1" }],
      },
      active_tool_calls: [
        {
          id: "tc-1",
          kind: "other",
          label: "get_delegation_status",
          status: "completed",
          input: null,
          output,
          content: null,
          locations: null,
          meta: null,
        },
      ],
    })
  }

  function hydratedToolInfo(output: ToolCallState["output"]) {
    const block = denormalizeSnapshot(snapshotWithOutput(output)).liveMessage
      ?.content[0]
    if (block?.type !== "tool_call") throw new Error("expected a tool_call")
    return block.info
  }

  // The bug: `JSON.stringify(tc.output)` shipped the backend's tagged enum as
  // the "raw output", so a delegation poll hydrated from a snapshot painted
  // `{"kind":"json","value":{"tasks":[…]}}` into the card instead of its rows.
  it("hydrates a json output as the payload text, not the {kind,value} envelope", () => {
    const info = hydratedToolInfo({
      kind: "json",
      value: {
        tasks: [
          {
            task_id: "48464f33-2df2-4b9f-9eba-9134a9cafbd9",
            status: "running",
            agent_type: "codex",
            message: "Running.",
          },
        ],
      },
    })
    expect(info.raw_output_chunks).toEqual([
      '{"tasks":[{"task_id":"48464f33-2df2-4b9f-9eba-9134a9cafbd9","status":"running","agent_type":"codex","message":"Running."}]}',
    ])
    expect(info.raw_output_total_bytes).toBe(info.raw_output_chunks[0].length)

    // ...and the card's parser reads it, which is the user-visible symptom.
    const reports = parseStatusReports(info.raw_output_chunks.join(""), null)
    expect(reports).toHaveLength(1)
    expect(reports[0].taskId).toBe("48464f33-2df2-4b9f-9eba-9134a9cafbd9")
    expect(reports[0].status).toBe("running")
    expect(reports[0].text).toBe("Running.")
  })

  it("hydrates a text output verbatim", () => {
    const info = hydratedToolInfo({ kind: "text", content: "file contents" })
    expect(info.raw_output_chunks).toEqual(["file contents"])
    expect(info.raw_output_total_bytes).toBe("file contents".length)
  })

  it("bounds oversized plain text when a reconnect hydrates the call", () => {
    const info = hydratedToolInfo({
      kind: "text",
      content: "x".repeat(300_000) + "\nlatest",
    })
    expect(info.raw_output_total_bytes).toBe(200_000)
    expect(info.raw_output_chunks.join("")).toHaveLength(200_000)
    expect(info.raw_output_chunks.join("")).toMatch(/\nlatest$/)
  })

  it("keeps oversized structured output parseable after hydration", () => {
    const payload = {
      tasks: [{ task_id: "task-1", message: "x".repeat(300_000) }],
    }
    const info = hydratedToolInfo({ kind: "json", value: payload })
    expect(JSON.parse(info.raw_output_chunks.join(""))).toEqual(payload)
  })

  // The backend promotes `{"error": "…"}` raw output to this variant, so the
  // inverse is that same object — readers find the error where they look.
  it("hydrates an error output as the {error} object it was promoted from", () => {
    const info = hydratedToolInfo({ kind: "error", message: "boom" })
    expect(info.raw_output_chunks).toEqual(['{"error":"boom"}'])
    expect(JSON.parse(info.raw_output_chunks[0])).toEqual({ error: "boom" })
  })

  it("leaves the chunks empty when the tool call has no output yet", () => {
    const info = hydratedToolInfo(null)
    expect(info.raw_output_chunks).toEqual([])
    expect(info.raw_output_total_bytes).toBe(0)
  })

  // An empty output is a real (empty) output, not an absent one — the live
  // reducer pushes `[""]` for `raw_output: ""` too, and the consumer's
  // `chunks.length > 0 ? joined : content` precedence must read the same on
  // both paths.
  it("keeps an empty text output as an empty chunk, not as no output", () => {
    const info = hydratedToolInfo({ kind: "text", content: "" })
    expect(info.raw_output_chunks).toEqual([""])
    expect(info.raw_output_total_bytes).toBe(0)
  })
})

describe("denormalizeSnapshot — last_error", () => {
  it("carries last_error.message into the patch", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({
        last_error: {
          message: " ACP protocol error: Forbidden ",
          code: "forbidden",
        },
      })
    )
    expect(patch.lastError).toBe("ACP protocol error: Forbidden")
    // The code rides along so the provider can localize the message the same
    // way it localizes the live `error` event.
    expect(patch.lastErrorCode).toBe("forbidden")
    expect(patch.lastErrorLevel).toBe("error")
    expect(patch.status).toBe("connected")
  })

  it("routes the level off the code", () => {
    const patch = denormalizeSnapshot(
      baseSnapshot({
        last_error: {
          message: "Failed to load session, starting new: gone",
          code: "session_load_fallback",
        },
      })
    )
    expect(patch.lastErrorLevel).toBe("warning")
  })

  it("defaults lastError to null when the field is absent", () => {
    const snap = baseSnapshot()
    delete (snap as { last_error?: unknown }).last_error
    const patch = denormalizeSnapshot(snap)
    expect(patch.lastError).toBeNull()
    expect(patch.lastErrorCode).toBeNull()
    expect(patch.status).toBe("connected")
  })
})

it("does not treat agent-supplied snapshot metadata as trusted OAuth progress", () => {
  const patch = denormalizeSnapshot(
    baseSnapshot({
      status: "prompting",
      live_message: {
        id: "lm",
        role: "assistant",
        started_at: "2026-11-11T09:00:00Z",
        content: [{ kind: "tool_call_ref", tool_call_id: "auth" }],
      },
      active_tool_calls: [
        {
          id: "auth",
          label: "mcp__notion__authenticate",
          kind: "other",
          status: "in_progress",
          input: {},
          output: null,
          content: null,
          locations: null,
          meta: {
            keep: true,
            "codeg.kimiMcpOAuth": {
              toolName: "mcp__notion__authenticate",
              server: "notion",
              phase: "waiting",
              url: "https://untrusted.example.test/authorize",
            },
          },
        },
      ],
    })
  )
  const block = patch.liveMessage?.content[0]
  expect(block?.type).toBe("tool_call")
  if (block?.type !== "tool_call") throw new Error("tool call missing")
  expect(block.info.meta?.["codeg.kimiMcpOAuth"]).toBeNull()
  expect(block.info.meta?.keep).toBe(true)
})
