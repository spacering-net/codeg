import { act, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  AUTO_COMPACT_DEFAULT_PERCENT,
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
    thresholdPercent: AUTO_COMPACT_DEFAULT_PERCENT,
    commands: null,
    agentType: "claude_code",
    conversationId: 7,
    folderId: 3,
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
      { conversationId: 7, folderId: 3 }
    )
  })

  it("does not send a conversation id the backend cannot pair", () => {
    // `send_prompt` rejects `conversation_id` without `folder_id`; a draft that
    // never persisted has one or neither, and compacting it is meaningless.
    for (const overrides of [
      { conversationId: null },
      { folderId: null },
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

  it("triggers at the configured share of the reported window", () => {
    // A 1M window at 70 % is 700k tokens — not the 80k absolute fallback, and
    // not the 40 % a 200k window would imply.
    mount(
      base({
        contextMaxTokens: 1_000_000,
        thresholdPercent: 70,
        usedTokens: 699_999,
      })
    )
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS * 2)
    })
    expect(sendPrompt).not.toHaveBeenCalled()

    mount(
      base({
        contextMaxTokens: 1_000_000,
        thresholdPercent: 70,
        usedTokens: 700_000,
      })
    )
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS)
    })
    expect(sendPrompt).toHaveBeenCalledTimes(1)
  })

  it("falls back to the absolute threshold until the window is known", () => {
    mount(
      base({
        contextMaxTokens: 0,
        thresholdPercent: 10,
        usedTokens: IDLE_COMPACTION_MIN_USED_TOKENS - 1,
      })
    )
    act(() => {
      vi.advanceTimersByTime(IDLE_COMPACTION_IDLE_MS * 2)
    })
    expect(sendPrompt).not.toHaveBeenCalled()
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
