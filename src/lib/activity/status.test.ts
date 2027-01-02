import { describe, expect, it } from "vitest"

import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import { combineStatuses, toolCallStatus } from "./status"

function call(overrides: Partial<AdaptedToolCallPart>): AdaptedToolCallPart {
  return {
    type: "tool-call",
    toolCallId: "c1",
    toolName: "Bash",
    input: '{"command":"ls"}',
    state: "output-available",
    ...overrides,
  }
}

describe("toolCallStatus", () => {
  it("maps the adapter's lifecycle states", () => {
    expect(toolCallStatus(call({}))).toBe("succeeded")
    expect(toolCallStatus(call({ state: "input-available" }))).toBe("running")
    expect(toolCallStatus(call({ state: "input-streaming" }))).toBe("pending")
    expect(
      toolCallStatus(call({ state: "output-error", errorText: "boom" }))
    ).toBe("failed")
  })

  it("keeps a promoted call with an unsettled ACP status running", () => {
    expect(toolCallStatus(call({ toolStatus: "in_progress" }))).toBe("running")
  })

  it("tells a declined call and an interrupted one apart from a failure", () => {
    expect(
      toolCallStatus(
        call({
          state: "output-error",
          errorText:
            "The user doesn't want to proceed with this tool use. The tool use was rejected",
        })
      )
    ).toBe("rejected")
    expect(
      toolCallStatus(
        call({
          state: "output-error",
          errorText: "[Request interrupted by user for tool use]",
        })
      )
    ).toBe("cancelled")
  })

  it("reads a call the user stopped in Codex as interrupted", () => {
    // Verbatim from a 0.179.0 rollout, which marks neither as an error.
    for (const output of [
      "Wall time: 4.0 seconds\naborted by user",
      "aborted by user after 2.8s",
    ]) {
      expect(toolCallStatus(call({ output }))).toBe("cancelled")
      expect(
        toolCallStatus(call({ state: "output-error", errorText: output }))
      ).toBe("cancelled")
    }
    // A command that prints the words is still one that ran.
    for (const output of [
      "aborted by user",
      "deploy aborted by user after 2.8s",
      "aborted by user after 2.8s\nretrying",
    ]) {
      expect(toolCallStatus(call({ output }))).toBe("succeeded")
    }
  })

  it("takes the transcript item's own status first", () => {
    expect(toolCallStatus(call({ itemStatus: "cancelled" }))).toBe("cancelled")
    expect(
      toolCallStatus(
        call({
          state: "output-error",
          itemStatus: "failed",
          errorText: "denied",
          approval: {
            request_id: "r1",
            intent: { action: "reject", scope: "once" },
          },
        })
      )
    ).toBe("rejected")
    // A failure the user had allowed is a plain failure.
    expect(
      toolCallStatus(
        call({
          state: "output-error",
          itemStatus: "failed",
          errorText: "boom",
          approval: {
            request_id: "r1",
            intent: { action: "allow", scope: "once" },
          },
        })
      )
    ).toBe("failed")
  })

  it("lets a pending permission win", () => {
    expect(toolCallStatus(call({}), { awaiting: true })).toBe("awaiting")
  })
})

describe("combineStatuses", () => {
  it("ranks live over waiting over failed over done", () => {
    expect(combineStatuses(["succeeded", "running", "failed"])).toBe("running")
    expect(combineStatuses(["failed", "awaiting"])).toBe("awaiting")
    expect(combineStatuses(["succeeded", "rejected"])).toBe("failed")
    expect(combineStatuses(["succeeded", "cancelled"])).toBe("succeeded")
    expect(combineStatuses(["cancelled", "cancelled"])).toBe("cancelled")
  })
})
