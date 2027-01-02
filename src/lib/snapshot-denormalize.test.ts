import { describe, expect, it } from "vitest"

import { denormalizeSnapshot } from "@/lib/snapshot-denormalize"
import type { LiveSessionSnapshot } from "@/lib/types"

function baseSnapshot(
  overrides: Partial<LiveSessionSnapshot> = {}
): LiveSessionSnapshot {
  return {
    connection_id: "conn-1",
    conversation_id: null,
    folder_id: null,
    status: "connected",
    external_id: null,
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

describe("denormalizeSnapshot — agents at work", () => {
  it("carries who works, and what else is still to come", () => {
    const agents = [{ conversation_id: 9, title: "tests" }]
    expect(
      denormalizeSnapshot(
        baseSnapshot({ agents_at_work: agents, agents_asks: true })
      )
    ).toMatchObject({
      agentsAtWork: agents,
      agentsMail: false,
      agentsAsks: true,
    })
  })

  it("reads their absence as nobody and nothing", () => {
    expect(denormalizeSnapshot(baseSnapshot())).toMatchObject({
      agentsAtWork: [],
      agentsMail: false,
      agentsAsks: false,
    })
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
