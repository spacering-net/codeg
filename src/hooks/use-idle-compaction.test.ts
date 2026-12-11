import { act, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  IDLE_COMPACTION_IDLE_MS,
  IDLE_COMPACTION_MIN_USED_TOKENS,
} from "@/lib/constants"
import {
  useIdleCompaction,
  type UseIdleCompactionOptions,
} from "./use-idle-compaction"

const sendPrompt = vi.fn().mockResolvedValue(true)

function base(
  overrides: Partial<UseIdleCompactionOptions> = {}
): UseIdleCompactionOptions {
  return {
    status: "connected",
    admitting: false,
    isViewer: false,
    usedTokens: IDLE_COMPACTION_MIN_USED_TOKENS,
    commands: null,
    agentType: "claude_code",
    conversationId: 7,
    hasLiveBackgroundWork: false,
    sendPrompt,
    ...overrides,
  }
}

function mount(options: UseIdleCompactionOptions) {
  return renderHook(
    (props: UseIdleCompactionOptions) => useIdleCompaction(props),
    { initialProps: options }
  )
}

beforeEach(() => {
  vi.useFakeTimers()
  // A real epoch: the cooldown compares against a ref that starts at 0, and a
  // tiny fake clock would look like "we just compacted".
  vi.setSystemTime(1_700_000_000_000)
  sendPrompt.mockClear()
})

afterEach(() => {
  vi.useRealTimers()
})

describe("useIdleCompaction", () => {
  it("sends Claude's /compact after the idle window at the threshold", () => {
    mount(base())
    expect(sendPrompt).not.toHaveBeenCalled()
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS)
    })
    expect(sendPrompt).toHaveBeenCalledWith(
      [{ type: "text", text: "/compact" }],
      { conversationId: 7 }
    )
  })

  it("does nothing below the context threshold", () => {
    mount(base({ usedTokens: IDLE_COMPACTION_MIN_USED_TOKENS - 1 }))
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS * 2)
    })
    expect(sendPrompt).not.toHaveBeenCalled()
  })

  it("never compacts a running turn, a viewer, or live background work", () => {
    for (const overrides of [
      { status: "prompting" },
      { admitting: true },
      { isViewer: true },
      { hasLiveBackgroundWork: true },
    ] satisfies Partial<UseIdleCompactionOptions>[]) {
      sendPrompt.mockClear()
      const { unmount } = mount(base(overrides))
      act(() => {
        vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS * 2)
      })
      expect(sendPrompt).not.toHaveBeenCalled()
      unmount()
    }
  })

  it("only compacts a non-Claude agent that advertises the command", () => {
    mount(base({ agentType: "codex" }))
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS * 2)
    })
    expect(sendPrompt).not.toHaveBeenCalled()

    mount(
      base({
        agentType: "codex",
        commands: [{ name: "compact" }],
      })
    )
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS)
    })
    expect(sendPrompt).toHaveBeenCalledTimes(1)
  })

  it("backs off for the cooldown after one compaction", () => {
    const { rerender } = mount(base())
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS)
    })
    expect(sendPrompt).toHaveBeenCalledTimes(1)

    // A new turn/usage re-arms the effect; the cooldown keeps it quiet.
    rerender(base({ usedTokens: IDLE_COMPACTION_MIN_USED_TOKENS + 1 }))
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS)
    })
    expect(sendPrompt).toHaveBeenCalledTimes(1)
  })
})
