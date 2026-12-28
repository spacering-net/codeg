import { describe, expect, it } from "vitest"
import {
  BACKGROUND_TASK_MARKER,
  isAsyncLaunchAckText,
  parseBackgroundTaskMarker,
} from "@/lib/background-agent"

describe("parseBackgroundTaskMarker", () => {
  it("parses a settled marker", () => {
    const output = `${BACKGROUND_TASK_MARKER}{"task_id":"abc123","status":"completed","summary":"Agent \\"Run pnpm build\\" finished","result":"Build OK"}`
    expect(parseBackgroundTaskMarker(output)).toEqual({
      taskId: "abc123",
      status: "completed",
      summary: 'Agent "Run pnpm build" finished',
      result: "Build OK",
      interim: false,
    })
  })

  // The detail parse and the live settle both add `"interim": true` when the
  // sub-agent's notification says it will notify again.
  it("parses an interim marker", () => {
    const output = `${BACKGROUND_TASK_MARKER}{"task_id":"a0a4","status":"completed","summary":"Agent \\"probe\\" is waiting on its own background work","result":"ok","interim":true}`
    expect(parseBackgroundTaskMarker(output)).toEqual({
      taskId: "a0a4",
      status: "completed",
      summary: 'Agent "probe" is waiting on its own background work',
      result: "ok",
      interim: true,
    })
    // Anything but `true` is no interim flag.
    expect(
      parseBackgroundTaskMarker(
        `${BACKGROUND_TASK_MARKER}{"task_id":"a0a4","status":"completed","summary":null,"result":null,"interim":"yes"}`
      )?.interim
    ).toBe(false)
  })

  it("parses an unsettled marker (null status — never rendered as running)", () => {
    const output = `${BACKGROUND_TASK_MARKER}{"task_id":"nores99","status":null,"summary":null,"result":null}`
    expect(parseBackgroundTaskMarker(output)).toEqual({
      taskId: "nores99",
      status: null,
      summary: null,
      result: null,
      interim: false,
    })
  })

  it("rejects non-marker output, malformed JSON, and missing task_id", () => {
    expect(parseBackgroundTaskMarker(null)).toBeNull()
    expect(parseBackgroundTaskMarker("plain tool output")).toBeNull()
    expect(
      parseBackgroundTaskMarker(`${BACKGROUND_TASK_MARKER}{not json`)
    ).toBeNull()
    expect(
      parseBackgroundTaskMarker(
        `${BACKGROUND_TASK_MARKER}{"status":"completed"}`
      )
    ).toBeNull()
  })
})

describe("isAsyncLaunchAckText", () => {
  it("matches the live wire ack and nothing else", () => {
    expect(
      isAsyncLaunchAckText(
        "Async agent launched successfully. (This tool result is internal metadata…)\nagentId: a793c…"
      )
    ).toBe(true)
    expect(isAsyncLaunchAckText("Sub-agent finished: all tests pass")).toBe(
      false
    )
    expect(isAsyncLaunchAckText(null)).toBe(false)
  })

  it("matches OpenCode 2's background subagent acknowledgement", () => {
    // packages/core/src/tool/plugin/subagent.ts `backgroundResult`, 2.2.0.
    expect(
      isAsyncLaunchAckText(
        "The subagent is working in the background (sessionID: ses_e825797d9ffeJ5H3F2cPQH0euo). You will be notified automatically when it finishes."
      )
    ).toBe(true)
  })

  it("matches Google Antigravity's invoke_subagent receipt", () => {
    expect(isAsyncLaunchAckText("Created the following subagent:")).toBe(true)
    expect(
      isAsyncLaunchAckText(
        'Created the following subagent:\n{\n  "conversationId":  "bd3cabb7-c298-4ced-ac05-8b72585fd4d4"\n}'
      )
    ).toBe(true)
    // A report that merely quotes it is not a launch.
    expect(
      isAsyncLaunchAckText("Done. Created the following subagent: none")
    ).toBe(false)
  })

  it("matches Grok's spawn_subagent background ack (leading position only)", () => {
    expect(
      isAsyncLaunchAckText(
        'Subagent started in background.\nsubagent_id: 019f9432-e0d8-74c3-bd02-0772c4e04a65\ntype: explore\n\nUse get_command_or_subagent_output with task_ids=["019f9432…"] and timeout_ms to wait for results.'
      )
    ).toBe(true)
    // Anchored at the start: a result that merely QUOTES the ack is not a launch.
    expect(
      isAsyncLaunchAckText(
        "The tool said: Subagent started in background.\nsubagent_id: x"
      )
    ).toBe(false)
  })
})
