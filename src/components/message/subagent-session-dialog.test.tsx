import { act, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  getSessionTranscript: vi.fn(),
  getSessionTranscriptItems: vi.fn(),
}))

vi.mock("@/lib/api/history-transcript", () => ({
  getConversationTranscript: vi.fn(),
  getConversationTranscriptItems: vi.fn(),
  getSessionTranscript: mocks.getSessionTranscript,
  getSessionTranscriptItems: mocks.getSessionTranscriptItems,
}))

// What the session's own parts know of its agent and account, in place of the
// parts.
vi.mock("@/components/message/content-parts-renderer", async () => {
  const { useTurnAgent } = await import("./turn-agent-context")
  function ContentPartsRenderer() {
    const { agentType, accountOf } = useTurnAgent()
    return (
      <output>
        {agentType} on {accountOf?.("nested-call")}
      </output>
    )
  }
  return { ContentPartsRenderer }
})

import enMessages from "@/i18n/messages/en.json"
import { SubagentSessionDialog } from "./subagent-session-dialog"
import { TurnAgentProvider } from "./turn-agent-context"

afterEach(() => {
  vi.useRealTimers()
})

describe("SubagentSessionDialog", () => {
  it("shows a failed read's message, not [object Object]", async () => {
    // The transport rejects with the backend's error object, not an `Error`.
    mocks.getSessionTranscript.mockRejectedValue({
      code: "not_found",
      message: "Not found",
      detail: "conversation 019a1cf0 not found",
    })
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SubagentSessionDialog
          open
          onOpenChange={() => {}}
          sessionId="019a1cf0-5aaa-7bbb-8ccc-0123456789ab"
          agentType="codex"
        />
      </NextIntlClientProvider>
    )
    expect(
      await screen.findByText("conversation 019a1cf0 not found")
    ).toBeInTheDocument()
    expect(screen.queryByText("[object Object]")).toBeNull()
  })

  it("reads the session on its account, where the ones it started are too, as its agent's", async () => {
    mocks.getSessionTranscript.mockResolvedValue({
      seq: 1,
      session: {},
      turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" }],
      items: [
        {
          id: "a1",
          turn_id: "t1",
          status: "completed",
          type: "assistant_text",
          text: "Done",
        },
      ],
    })
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        {/* The conversation has gone on with another agent since. */}
        <TurnAgentProvider
          value={{ agentType: "claude_code", conversationId: 7 }}
        >
          <SubagentSessionDialog
            open
            onOpenChange={() => {}}
            sessionId="019a1cf0-5aaa-7bbb-8ccc-0123456789ab"
            agentType="codex"
            instance="codex@work"
          />
        </TurnAgentProvider>
      </NextIntlClientProvider>
    )
    expect(await screen.findByText("codex on codex@work")).toBeInTheDocument()
    expect(mocks.getSessionTranscript).toHaveBeenLastCalledWith(
      "codex",
      "019a1cf0-5aaa-7bbb-8ccc-0123456789ab",
      "codex@work"
    )
  })

  it("reads once more when the sub-agent finishes, even while a read is out", async () => {
    // Begun before the sub-agent's last words, and still out when it ends.
    mocks.getSessionTranscript.mockReset()
    mocks.getSessionTranscript.mockReturnValueOnce(new Promise(() => {}))
    mocks.getSessionTranscript.mockResolvedValueOnce({
      seq: 1,
      session: {},
      turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" }],
      items: [
        {
          id: "a1",
          turn_id: "t1",
          status: "completed",
          type: "assistant_text",
          text: "In conclusion",
        },
      ],
    })
    const dialog = (live: boolean) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SubagentSessionDialog
          open
          onOpenChange={() => {}}
          sessionId="019a1cf0-5aaa-7bbb-8ccc-0123456789ab"
          agentType="codex"
          instance="codex@work"
          live={live}
        />
      </NextIntlClientProvider>
    )
    const { rerender } = render(dialog(true))
    expect(mocks.getSessionTranscript).toHaveBeenCalledTimes(1)

    rerender(dialog(false))
    expect(await screen.findByText("codex on codex@work")).toBeInTheDocument()
    expect(mocks.getSessionTranscript).toHaveBeenCalledTimes(2)
  })

  it("reads the calls a snapshot cut, a part at a time and once each", async () => {
    vi.useFakeTimers()
    const call = (id: string, output?: string) => ({
      id,
      turn_id: "t1",
      status: "completed",
      type: "tool_call",
      name: "exec_command",
      canonical: "shell",
      output,
    })
    mocks.getSessionTranscript.mockImplementation(async () => ({
      seq: 1,
      session: {},
      turns: [{ turn_id: "t1", attempt: 1 }],
      items: [call("c0"), call("c1"), call("c2", "in full")],
      trimmed: ["c0", "c1"],
    }))
    mocks.getSessionTranscriptItems.mockImplementation(
      async (_agent, _session, _instance, ids: string[]) => ({
        items: [call(ids[0], "read back")],
        rest: ids.slice(1),
      })
    )
    const asked = () =>
      mocks.getSessionTranscriptItems.mock.calls.map((args) => args[3])
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SubagentSessionDialog
          open
          onOpenChange={() => {}}
          sessionId="child-1"
          agentType="codex"
          live
        />
      </NextIntlClientProvider>
    )
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100)
    })
    expect(asked()).toEqual([["c0", "c1"], ["c1"]])

    // The child is read again while it works, which cuts them again.
    const reads = mocks.getSessionTranscript.mock.calls.length
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000)
    })
    expect(mocks.getSessionTranscript.mock.calls.length).toBeGreaterThan(reads)
    expect(asked()).toHaveLength(2)
  })
})
