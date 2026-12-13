import { act, render, screen } from "@testing-library/react"
import { Profiler } from "react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi, type Mock } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { SessionStats, TurnUsage } from "@/lib/types"

// The connection store only supplies the LIVE context window. Most tests here
// are about the token breakdown, which comes from the runtime store, so the
// connection is absent (a composer with no live agent attached) unless a test
// sets one.
const live = vi.hoisted(() => {
  const state = {
    conn: undefined as unknown,
    listeners: new Set<() => void>(),
  }
  return {
    state,
    // Stable: the component's useCallback deps include it.
    store: {
      getConnection: () => state.conn,
      subscribeKey: (_key: string, cb: () => void) => {
        state.listeners.add(cb)
        return () => state.listeners.delete(cb)
      },
    },
  }
})
vi.mock("@/contexts/acp-connections-context", () => ({
  useConnectionStore: () => live.store,
}))
vi.mock("@/contexts/tab-context", () => ({ useTabStore: vi.fn() }))
// The account limits at the popover's end have their own tests; here only
// what they are asked to show.
const limits = vi.hoisted(() => ({
  props: [] as Array<{ agentType: string; reportId?: string | null }>,
}))
vi.mock("@/components/usage-limits/composer-usage-limits", () => ({
  ComposerUsageLimits: (props: {
    agentType: string
    reportId?: string | null
  }) => {
    limits.props.push(props)
    return null
  },
}))
vi.mock("@/stores/conversation-runtime-store", () => ({
  useConversationRuntimeStore: vi.fn(),
}))

import { ComposerContextUsage } from "./composer-context-usage"
import { useTabStore } from "@/contexts/tab-context"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime-store"

const mockTabs = useTabStore as unknown as Mock
const mockRuntime = useConversationRuntimeStore as unknown as Mock

const copy = enMessages.Folder.statusBar.tokens

type TabSlice = {
  tabs: Array<{
    id: string
    kind: string
    conversationId: number | null
    runtimeConversationId?: number
  }>
}
type RuntimeSlice = {
  byConversationId: Map<number, { sessionStats: SessionStats | null }>
}

function usage(over: Partial<TurnUsage> = {}): TurnUsage {
  return {
    input_tokens: 0,
    output_tokens: 0,
    cache_creation_input_tokens: 0,
    cache_read_input_tokens: 0,
    ...over,
  }
}

/** Render the indicator for a conversation whose session reports `total`. */
function renderUsage(total: TurnUsage | null) {
  const tabs: TabSlice = {
    tabs: [{ id: "tab-1", kind: "conversation", conversationId: 7 }],
  }
  const runtime: RuntimeSlice = {
    byConversationId: new Map([
      [
        7,
        {
          sessionStats: total
            ? ({
                total_usage: total,
                total_duration_ms: 0,
              } as SessionStats)
            : null,
        },
      ],
    ]),
  }
  mockTabs.mockImplementation((sel: (s: TabSlice) => unknown) => sel(tabs))
  mockRuntime.mockImplementation((sel: (s: RuntimeSlice) => unknown) =>
    sel(runtime)
  )
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ComposerContextUsage tabId="tab-1" />
    </NextIntlClientProvider>
  )
}

async function openPopover() {
  await userEvent.click(screen.getByRole("button"))
}

/** The value rendered next to `label` inside the popover. */
function valueFor(label: string): string {
  const row = screen.getByText(label).parentElement
  return row?.lastElementChild?.textContent ?? ""
}

describe("ComposerContextUsage cache hit rate", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    live.state.conn = undefined
    live.state.listeners.clear()
  })

  it("measures cache reads against everything that entered as context", async () => {
    renderUsage(
      usage({
        input_tokens: 1_000,
        output_tokens: 500,
        cache_creation_input_tokens: 1_000,
        cache_read_input_tokens: 8_000,
      })
    )
    await openPopover()

    // 8000 / (1000 + 1000 + 8000). Cache WRITES stay in the denominator —
    // dropping them would read 88.9% and make re-written context look free.
    expect(valueFor(copy.cacheHit)).toBe("80.0%")
  })

  it("stays silent when the session reports no cache counters at all", async () => {
    // The shape a self-hosted OpenAI-compatible endpoint produces: real input
    // and output, no cache accounting anywhere. "0.0%" would be a confident
    // wrong answer — codeg cannot tell an idle cache from an unreported one.
    renderUsage(usage({ input_tokens: 5_000, output_tokens: 400 }))
    await openPopover()

    expect(screen.getByText(copy.input)).toBeInTheDocument()
    expect(screen.queryByText(copy.cacheHit)).not.toBeInTheDocument()
  })

  it("still reports a genuine 0% once anything has been written to cache", async () => {
    // A first turn writes the cache and reads nothing back: the miss is real
    // and measured, so it is shown rather than hidden.
    renderUsage(
      usage({ input_tokens: 2_000, cache_creation_input_tokens: 6_000 })
    )
    await openPopover()

    expect(valueFor(copy.cacheHit)).toBe("0.0%")
  })

  it("renders nothing at all for a conversation with no usage", () => {
    renderUsage(null)
    expect(screen.queryByRole("button")).not.toBeInTheDocument()
  })
})

/** Render the indicator for a session whose stats are supplied wholesale. */
function renderStats(stats: SessionStats | null) {
  const tabs: TabSlice = {
    tabs: [{ id: "tab-1", kind: "conversation", conversationId: 7 }],
  }
  const runtime: RuntimeSlice = {
    byConversationId: new Map([[7, { sessionStats: stats }]]),
  }
  mockTabs.mockImplementation((sel: (s: TabSlice) => unknown) => sel(tabs))
  mockRuntime.mockImplementation((sel: (s: RuntimeSlice) => unknown) =>
    sel(runtime)
  )
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ComposerContextUsage tabId="tab-1" />
    </NextIntlClientProvider>
  )
}

describe("ComposerContextUsage zeroed counters", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    live.state.conn = undefined
    live.state.listeners.clear()
  })

  it("hides a breakdown of zeros rather than claiming nothing was spent", async () => {
    // Qoder redacts every counter to 0 for its own hosted models, so a session
    // that plainly produced replies arrives with an all-zero usage. "Total 0"
    // is a confident wrong answer; the occupancy it DOES report still shows.
    renderStats({
      total_usage: usage(),
      total_tokens: 0,
      total_duration_ms: 0,
      context_window_usage_percent: 16.74,
    } as SessionStats)

    expect(screen.getByText("16.7%")).toBeInTheDocument()
    await openPopover()
    expect(screen.queryByText(copy.input)).not.toBeInTheDocument()
    expect(screen.queryByText(copy.total)).not.toBeInTheDocument()
    // Nor a "Used / Max --": the two counts were never reported, and an empty
    // labelled row reads as a figure that failed to load.
    expect(screen.queryByText(copy.usedMax)).not.toBeInTheDocument()
  })

  it("shows the emptied context a completed compaction reported, not the stale pre-compaction figure", async () => {
    // Claude's adapter answers a compact boundary with used=0 and the model's
    // window; the reducer stores it as a real measurement (CONTEXT_COMPACTED).
    // Falling back to sessionStats there left the ring stuck at the figure the
    // compaction had just replaced, so "Compact now" looked like a no-op.
    live.state.conn = { usage: { used: 0, size: 1_000_000 } }
    renderStats({
      total_usage: usage(),
      total_tokens: 0,
      total_duration_ms: 0,
      context_window_used_tokens: 168_210,
      context_window_max_tokens: 1_000_000,
      context_window_usage_percent: 16.8,
    } as SessionStats)

    expect(screen.getByText("0.0%")).toBeInTheDocument()
    await openPopover()
    expect(valueFor(copy.usedMax)).toBe("0 / 1M")
  })

  it("renders nothing when the counters are zero and no occupancy is known", () => {
    // What the qoder session looked like before the ratio was read: a lone
    // "0" that was neither a measurement nor an affordance.
    renderStats({
      total_usage: usage(),
      total_tokens: 0,
      total_duration_ms: 0,
    } as SessionStats)

    expect(screen.queryByRole("button")).not.toBeInTheDocument()
  })

  it("keeps the cache hit rate with the context figures, under Used / Max", async () => {
    // It is a ratio, not a token count, so it belongs beside the other context
    // figures rather than at the foot of the breakdown — and as an immediate
    // sibling of "Used / Max", with no rule of its own fencing off one line.
    renderStats({
      total_usage: usage({
        input_tokens: 1_000,
        output_tokens: 500,
        cache_creation_input_tokens: 1_000,
        cache_read_input_tokens: 8_000,
      }),
      total_tokens: 10_500,
      total_duration_ms: 0,
      context_window_used_tokens: 10_000,
      context_window_max_tokens: 200_000,
      context_window_usage_percent: 5,
    } as SessionStats)
    await openPopover()

    const usedMaxRow = screen.getByText(copy.usedMax).parentElement
    const cacheRow = screen.getByText(copy.cacheHit).parentElement
    expect(usedMaxRow?.nextElementSibling).toBe(cacheRow)
    expect(cacheRow?.className).not.toMatch(/border-t/)
  })

  it("still shows the breakdown once any counter is non-zero", async () => {
    renderStats({
      total_usage: usage({ input_tokens: 2_803, output_tokens: 19 }),
      total_tokens: 2_822,
      total_duration_ms: 0,
      context_window_used_tokens: 2_803,
      context_window_max_tokens: 180_000,
      context_window_usage_percent: 1.5572,
    } as SessionStats)

    expect(screen.getByText("1.6%")).toBeInTheDocument()
    await openPopover()
    expect(valueFor(copy.usedMax)).toBe("2.8K / 180K")
    expect(valueFor(copy.input)).toBe("2.8K")
    expect(valueFor(copy.total)).toBe("2.8K")
  })
})

describe("ComposerContextUsage live context window", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    live.state.conn = undefined
    live.state.listeners.clear()
  })

  it("draws nothing again while only a streaming reply moves through the connection", () => {
    // The store hands out a new connection on every event of a streaming
    // reply; the ring reads only its `usage`. Read whole, it drew the ring
    // and its popover again some forty times a second.
    const used = { used: 50_000, size: 200_000 }
    live.state.conn = { usage: used, liveMessage: null }
    mockTabs.mockImplementation((sel: (s: { tabs: unknown[] }) => unknown) =>
      sel({ tabs: [{ id: "tab-1", kind: "conversation", conversationId: 7 }] })
    )
    mockRuntime.mockImplementation(
      (sel: (s: { byConversationId: Map<number, unknown> }) => unknown) =>
        sel({ byConversationId: new Map() })
    )
    let draws = 0
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <Profiler id="usage" onRender={() => (draws += 1)}>
          <ComposerContextUsage tabId="tab-1" />
        </Profiler>
      </NextIntlClientProvider>
    )
    const settled = draws
    const emit = (conn: unknown) =>
      act(() => {
        live.state.conn = conn
        for (const cb of live.state.listeners) cb()
      })
    emit({ usage: used, liveMessage: { id: "m", content: [] } })
    emit({ usage: used, liveMessage: { id: "m", content: [{}] } })
    expect(draws).toBe(settled)
    expect(screen.getByRole("button").getAttribute("title")).toContain("25.0%")

    // A new figure still reaches it.
    emit({ usage: { used: 100_000, size: 200_000 }, liveMessage: null })
    expect(draws).toBeGreaterThan(settled)
    expect(screen.getByRole("button").getAttribute("title")).toContain("50.0%")
  })
})

describe("ComposerContextUsage account limits", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    live.state.listeners.clear()
    limits.props.length = 0
    mockTabs.mockImplementation((sel: (s: { tabs: unknown[] }) => unknown) =>
      sel({ tabs: [{ id: "tab-1", kind: "conversation", conversationId: 7 }] })
    )
    mockRuntime.mockImplementation(
      (sel: (s: { byConversationId: Map<number, unknown> }) => unknown) =>
        sel({ byConversationId: new Map() })
    )
  })

  function renderWithAgent() {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <ComposerContextUsage tabId="tab-1" agentType="claude_code" />
      </NextIntlClientProvider>
    )
  }

  it("asks for the report the session's own login draws on", async () => {
    live.state.conn = {
      usage: { used: 50_000, size: 200_000 },
      liveMessage: null,
      usageReportId: "claude:work",
    }
    renderWithAgent()
    await openPopover()
    expect(limits.props[limits.props.length - 1]).toEqual({
      agentType: "claude_code",
      reportId: "claude:work",
    })
  })

  it("leaves the agent's configured account while the session has none", async () => {
    live.state.conn = {
      usage: { used: 50_000, size: 200_000 },
      liveMessage: null,
    }
    renderWithAgent()
    await openPopover()
    expect(limits.props[limits.props.length - 1]).toEqual({
      agentType: "claude_code",
      reportId: null,
    })
  })
})

describe("ComposerContextUsage manual compaction", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    window.localStorage.clear()
    live.state.conn = undefined
    live.state.listeners.clear()
    mockTabs.mockImplementation((sel: (s: { tabs: unknown[] }) => unknown) =>
      sel({ tabs: [{ id: "tab-1", kind: "conversation", conversationId: 7 }] })
    )
  })

  function renderAt(percent: number, props: Record<string, unknown> = {}) {
    mockRuntime.mockImplementation(
      (sel: (s: { byConversationId: Map<number, unknown> }) => unknown) =>
        sel({
          byConversationId: new Map([
            [
              7,
              {
                sessionStats: {
                  total_usage: usage({ input_tokens: 1_000 }),
                  total_tokens: 1_000,
                  total_duration_ms: 0,
                  context_window_usage_percent: percent,
                },
              },
            ],
          ]),
        })
    )
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <ComposerContextUsage tabId="tab-1" {...props} />
      </NextIntlClientProvider>
    )
  }

  it("offers the action and sends it when the owner clicks", async () => {
    const onCompact = vi.fn()
    renderAt(10, { onCompact, compactAvailable: true })
    await openPopover()

    const button = screen.getByTestId("compact-context-now")
    expect(button).toHaveTextContent(copy.compactNow)
    expect(button).toBeEnabled()
    await userEvent.click(button)
    expect(onCompact).toHaveBeenCalledTimes(1)
  })

  it("warns at the configured share and again at 90%, without blocking the action", async () => {
    const onCompact = vi.fn()
    const { unmount } = renderAt(72, { onCompact, compactAvailable: true })
    await openPopover()
    expect(screen.getByText(copy.contextHigh)).toBeInTheDocument()
    expect(screen.queryByText(copy.contextCritical)).not.toBeInTheDocument()
    unmount()

    renderAt(95, { onCompact, compactAvailable: true })
    await openPopover()
    expect(screen.getByText(copy.contextCritical)).toBeInTheDocument()
    // The trigger and the popover both print the figure; the ring's copy is
    // the one that turns critical.
    const colored = screen
      .getAllByText("95.0%")
      .filter((node) => node.classList.contains("text-destructive"))
    expect(colored).toHaveLength(1)
  })

  it("is disabled when a turn or background work blocks compaction", async () => {
    renderAt(50, { onCompact: vi.fn(), compactAvailable: false })
    await openPopover()
    expect(screen.getByTestId("compact-context-now")).toBeDisabled()
  })

  it("hides the action on a surface that may not prompt the agent", async () => {
    renderAt(50)
    await openPopover()
    expect(screen.queryByTestId("compact-context-now")).not.toBeInTheDocument()
  })

  it("stores this conversation's auto-compact share, not a global one", async () => {
    renderAt(10, { onCompact: vi.fn(), compactAvailable: true })
    await openPopover()

    const select = screen.getByTestId("auto-compact-percent")
    expect(select).toHaveValue("40")
    await userEvent.selectOptions(select, "40")
    expect(window.localStorage.getItem("codeg:auto-compact-percent:v1:7")).toBe(
      "40"
    )
  })

  it("offers every five percent from 10 to 90", async () => {
    renderAt(10, { onCompact: vi.fn(), compactAvailable: true })
    await openPopover()
    const select = screen.getByTestId(
      "auto-compact-percent"
    ) as HTMLSelectElement
    const values = Array.from(select.options, (option) => Number(option.value))
    expect(values).toEqual(
      Array.from({ length: 17 }, (_, index) => 10 + index * 5)
    )
  })

  it("uses the configured share to decide when the warning starts", async () => {
    window.localStorage.setItem("codeg:auto-compact-percent:v1:7", "80")
    renderAt(75, { onCompact: vi.fn(), compactAvailable: true })
    await openPopover()
    expect(screen.queryByText(copy.contextHigh)).not.toBeInTheDocument()
    expect(screen.getByTestId("auto-compact-percent")).toHaveValue("80")
  })
})
