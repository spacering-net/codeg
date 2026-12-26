import { act, render } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { Item, ToolCanonical } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"
import {
  extractLiveEditStats,
  LiveTurnStats,
  speedSampleOf,
} from "./live-turn-stats"

// --- fixtures --------------------------------------------------------------

let itemCounter = 0
/** Every fixture item starts at the epoch, where the turn's clock starts. */
const AT0 = new Date(0).toISOString()

// A finished call of the family the backend gave it, with a deliberately
// non-descript name ("tool"), so the stats follow the family and the input
// alone — a name rule can't mask a regression.
function call(
  canonical: ToolCanonical,
  input: unknown,
  extra: Partial<Extract<Item, { type: "tool_call" }>> = {}
): Item {
  itemCounter += 1
  return {
    id: `tc-${itemCounter}`,
    turn_id: "t1",
    at: AT0,
    type: "tool_call",
    status: "completed",
    name: "tool",
    canonical,
    input,
    ...extra,
  }
}

function text(value: string): Item {
  itemCounter += 1
  return {
    id: `x-${itemCounter}`,
    turn_id: "t1",
    at: AT0,
    type: "assistant_text",
    status: "in_progress",
    text: value,
  }
}

function reasoning(value: string): Item {
  itemCounter += 1
  return {
    id: `r-${itemCounter}`,
    turn_id: "t1",
    at: AT0,
    type: "reasoning",
    status: "in_progress",
    text: value,
  }
}

function turn(items: Item[], key = "t1"): TimelineTurnView {
  return { key, turn: { turn_id: key, attempt: 1 }, items, live: true }
}

const writeInput = (content: string, filePath: string) => ({
  content,
  file_path: filePath,
})

// A minimal codex-style patch: an `apply_patch` call's input is the patch.
const applyPatch = (body: string) => `*** Begin Patch\n${body}\n*** End Patch`

// --- tests -----------------------------------------------------------------

describe("extractLiveEditStats", () => {
  it("counts a write tool's added lines and file", () => {
    const stats = extractLiveEditStats([
      call("write", writeInput("a\nb\nc", "x.ts")),
    ])
    expect(stats).toEqual({ files: 1, additions: 3, deletions: 0 })
  })

  it("counts an apply_patch tool's added lines and file", () => {
    const stats = extractLiveEditStats([
      call("edit", applyPatch("*** Add File: new.ts\n+alpha\n+beta"), {
        name: "apply_patch",
      }),
    ])
    expect(stats).toEqual({ files: 1, additions: 2, deletions: 0 })
  })

  it("dedupes files and sums line counts across blocks", () => {
    const stats = extractLiveEditStats([
      call("write", writeInput("a", "same.ts")),
      call("write", writeInput("b\nc", "same.ts")),
    ])
    expect(stats).toEqual({ files: 1, additions: 3, deletions: 0 })
  })

  it("takes a call's structured changes over its input", () => {
    const stats = extractLiveEditStats([
      call(
        "edit",
        { file_path: "ignored.ts", old_string: "a", new_string: "b" },
        {
          changes: [
            {
              op: "update",
              path: "src/a.ts",
              hunks: [
                {
                  old_start: 1,
                  old_lines: 1,
                  new_start: 1,
                  new_lines: 2,
                  lines: ["-a", "+b", "+c"],
                },
              ],
            },
          ],
        }
      ),
    ])
    expect(stats).toEqual({ files: 1, additions: 2, deletions: 1 })
  })

  it("ignores non-edit blocks", () => {
    const stats = extractLiveEditStats([
      text("hello"),
      call("shell", { command: "ls" }),
    ])
    expect(stats).toEqual({ files: 0, additions: 0, deletions: 0 })
  })

  it("returns a stable result when called repeatedly (cache hit)", () => {
    const items = [call("write", writeInput("a\nb", "x.ts"))]
    const first = extractLiveEditStats(items)
    const second = extractLiveEditStats(items)
    expect(second).toEqual(first)
    expect(first).toEqual({ files: 1, additions: 2, deletions: 0 })
  })

  it("reuses a cached call's contribution when it reappears in a new turn", () => {
    // The transcript keeps an unchanged item's object across streaming
    // deltas, so the same item shows up in successive views. The per-item
    // cache must still aggregate it correctly alongside new calls.
    const shared = call("write", writeInput("a\nb\nc", "x.ts"))
    const before = extractLiveEditStats([shared])
    expect(before).toEqual({ files: 1, additions: 3, deletions: 0 })

    const added = call("write", writeInput("p\nq", "z.ts"))
    const after = extractLiveEditStats([shared, added])
    expect(after).toEqual({ files: 2, additions: 5, deletions: 0 })
  })
})

describe("speedSampleOf", () => {
  it("takes the root agent's text and reasoning alone, in order", () => {
    const sample = speedSampleOf(
      turn([
        reasoning("think"),
        call("write", writeInput("a", "x.ts")),
        { ...text("child"), parent_id: "tc-1" },
        text("answer"),
      ])
    )
    expect(sample).toEqual({ id: "t1", texts: ["think", "answer"] })
  })
})

describe("LiveTurnStats", () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  // That the agent is at work, and at what — thinking, running a step,
  // writing — is the transcript's to say: its header reads "Working", the step
  // shimmers and a ring turns at the foot of its rail. The row above the
  // composer keeps only its figures: no word, and no pulsing agent mark.
  it("opens on the time, with no mark or word for what the agent is doing", () => {
    vi.useFakeTimers()
    vi.setSystemTime(65_000)
    for (const items of [
      [reasoning("Checking the logs")],
      [text("Writing the fix")],
    ]) {
      const view = render(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <LiveTurnStats turn={turn(items)} />
        </NextIntlClientProvider>
      )
      const row = view.container.firstElementChild!.firstElementChild!
      expect(row.children).toHaveLength(1)
      expect(
        row.firstElementChild!.querySelector("svg.lucide-timer")
      ).toBeTruthy()
      expect(row.querySelectorAll("svg")).toHaveLength(1)
      expect(row.querySelector(".animate-pulse")).toBeNull()
      expect(row.textContent).toBe("1m 5s")
      view.unmount()
    }
  })

  it("suspends the elapsed timer while paused and catches up on resume", () => {
    vi.useFakeTimers()
    vi.setSystemTime(10_000)
    const running = turn([text("Working on it")])

    const view = render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <LiveTurnStats turn={running} paused />
      </NextIntlClientProvider>
    )
    expect(view.container.textContent).toBe("10s")

    act(() => {
      vi.advanceTimersByTime(15_000)
    })
    expect(view.container.textContent).toBe("10s")

    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <LiveTurnStats turn={running} paused={false} />
      </NextIntlClientProvider>
    )
    act(() => {
      vi.advanceTimersByTime(0)
    })
    expect(view.container.textContent).toBe("25s")
    view.unmount()
  })
})
