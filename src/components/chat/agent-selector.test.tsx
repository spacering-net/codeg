import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest"

// MUST mock the hook BEFORE importing the component under test.
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: vi.fn(),
}))
vi.mock("@/lib/api", () => ({
  acpReorderAgents: vi.fn(),
}))
const found = vi.hoisted(() => ({ snapshots: [] as ReadinessSnapshot[] }))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: async () => found.snapshots,
  subscribeAgentReadiness: () => () => {},
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  onTransportReconnect: () => null,
}))
const pointerKind = vi.hoisted(() => ({ coarse: false }))
vi.mock("@/hooks/use-is-coarse-pointer", () => ({
  useIsCoarsePointer: () => pointerKind.coarse,
}))
vi.mock("sonner", async (importOriginal) => ({
  ...(await importOriginal<typeof import("sonner")>()),
  toast: { error: vi.fn() },
}))

import { toast } from "sonner"
import { AgentSelector } from "./agent-selector"
import { notInstalled } from "@/components/agents/readiness-row/test-fixtures"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { resetAgentAvailability } from "@/hooks/use-agent-availability"
import { acpReorderAgents } from "@/lib/api"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import { getAgentLabel, setCustomAgentDisplay } from "@/lib/custom-agents"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

const mockUseAcpAgents = vi.mocked(useAcpAgents)
const mockReorder = vi.mocked(acpReorderAgents)

function agent(
  agentType: AgentType,
  overrides: Partial<AcpAgentInfo> = {}
): AcpAgentInfo {
  return {
    agent_type: agentType,
    skills_capable: true,
    registry_id: `${agentType}-registry`,
    registry_version: null,
    supports_custom_version: false,
    name: agentType,
    description: "",
    available: true,
    distribution_type: "system",
    is_acp_adapter: false,
    custom_source: null,
    enabled: true,
    sort_order: 0,
    installed_version: null,
    host_tools_agent_mode: false,
    env: {},
    config_json: null,
    config_file_path: null,
    codex_auth_json: null,
    codex_config_toml: null,
    codex_model_catalog: null,
    codex_sandbox_settings: null,
    grok_config_toml: null,
    grok_settings: null,
    hermes_config_yaml: null,
    cursor_cli_config_json: null,
    cursor_settings: null,
    icon_url: null,
    ...overrides,
  }
}

function renderWithIntl(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

beforeAll(() => {
  // jsdom doesn't implement ResizeObserver; the component constructs one in
  // a useEffect to drive the sliding-indicator animation. Stub before any
  // test renders so render() doesn't throw.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  ;(globalThis as any).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
})

/**
 * jsdom has no layout engine, so the overflow math would otherwise see zeros
 * everywhere. Feed it widths keyed off `data-slot`, which is exactly what the
 * component measures: the wrapper (how much room there is), an icon-only pill
 * (the unit every fit is counted in) and the "more" button.
 *
 * `offsetWidth`, not `getBoundingClientRect`: the component measures in LAYOUT
 * px so its arithmetic stays correct under a CSS transform (a canvas card at
 * 60% zoom). Stubbing the rect instead would make these tests pass against code
 * that is wrong everywhere a transform exists.
 */
function stubLayout({
  wrapper = 300,
  pill = 38,
  more = 32,
}: { wrapper?: number; pill?: number; more?: number } = {}) {
  return vi
    .spyOn(HTMLElement.prototype, "offsetWidth", "get")
    .mockImplementation(function (this: HTMLElement) {
      const slot = this.dataset.slot
      return slot === "agent-selector"
        ? wrapper
        : slot === "agent-pill"
          ? pill
          : slot === "agent-selector-more"
            ? more
            : 0
    })
}

const MANY_AGENTS: AgentType[] = [
  "claude_code",
  "codex",
  "open_code",
  "gemini",
  "open_claw",
  "cline",
  "hermes",
  "code_buddy",
  "kimi_code",
  "pi",
  "grok",
  "cursor",
  "deepseek",
]

function pills(container: HTMLElement) {
  return Array.from(container.querySelectorAll('[data-slot="agent-pill"]'))
}

beforeEach(() => {
  mockUseAcpAgents.mockReset()
  mockReorder.mockReset()
  mockReorder.mockResolvedValue(undefined)
  pointerKind.coarse = false
  found.snapshots = []
  resetAgentAvailability()
  vi.mocked(toast.error).mockReset()
  vi.restoreAllMocks()
})

describe("AgentSelector", () => {
  it("shows the empty state when no enabled agents are returned", () => {
    mockUseAcpAgents.mockReturnValue({
      agents: [],
      fresh: true,
      refresh: async () => {},
    })
    const onOpenSettings = vi.fn()
    renderWithIntl(
      <AgentSelector
        onSelect={() => {}}
        onOpenAgentsSettings={onOpenSettings}
      />
    )
    expect(screen.getByText("No enabled agents")).toBeInTheDocument()
    fireEvent.click(
      screen.getByRole("button", { name: "Open Agents settings" })
    )
    expect(onOpenSettings).toHaveBeenCalledTimes(1)
  })

  it("clicking an available agent invokes onSelect with its agent_type", () => {
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex")],
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={onSelect}
        onFallback={vi.fn()}
      />
    )
    // The agent_type's display label comes from AGENT_LABELS; clicking the
    // codex button by role/title is the most stable selector.
    const buttons = screen.getAllByRole("button")
    // First button is the selected (claude_code), second is codex.
    fireEvent.click(buttons[1])
    expect(onSelect).toHaveBeenCalledTimes(1)
    expect(onSelect).toHaveBeenCalledWith("codex")
  })

  it("fires onFallback (not onSelect) when the preferred agent is unavailable", async () => {
    // Regression guard: this is the fix path for stale-default resolution.
    // If onFallback is supplied it must receive the substitute; onSelect
    // must NOT fire, because the caller treats onSelect as a confirmed user
    // choice (which would mask a downstream correction effect).
    mockUseAcpAgents.mockReturnValue({
      agents: [
        agent("claude_code", { available: false }),
        agent("codex"),
        agent("gemini"),
      ],
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    const onFallback = vi.fn()
    renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={onSelect}
        onFallback={onFallback}
      />
    )
    await waitFor(() => {
      expect(onFallback).toHaveBeenCalledTimes(1)
    })
    expect(onFallback).toHaveBeenCalledWith("codex")
    expect(onSelect).not.toHaveBeenCalled()
  })

  it("falls back through onSelect when onFallback is not provided (legacy)", async () => {
    // Without onFallback, the auto-pick must still surface as onSelect for
    // backwards compatibility with older call sites.
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("codex"), agent("gemini")],
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    renderWithIntl(
      <AgentSelector defaultAgentType={undefined} onSelect={onSelect} />
    )
    await waitFor(() => {
      expect(onSelect).toHaveBeenCalled()
    })
    expect(onSelect).toHaveBeenCalledWith("codex")
  })

  it("keeps the icon wrapper a flex box so the mark stays vertically centered", () => {
    // jsdom has no layout engine, so this guards the cause rather than the
    // symptom: as a bare inline box the wrapper lays the icon out on a text
    // baseline and grows by the strut's descender (20px around a 16px mark),
    // which pushes every icon ~2px above the pill's centerline while the
    // label sits dead center. Measured in a real engine; assert the class
    // here so a future markup cleanup can't silently drop it.
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("codex")],
      fresh: true,
      refresh: async () => {},
    })
    renderWithIntl(
      <AgentSelector defaultAgentType="codex" onSelect={() => {}} />
    )
    const wrapper = screen.getByRole("button").firstElementChild
    expect(wrapper).toHaveClass("inline-flex")
  })

  it("keeps every agent in the row while nothing can be measured", () => {
    // No layout stub: every box reports 0, which is also what the very first
    // client render sees. Guessing a cut from that would hide agents that had
    // room all along, so the row must stay whole.
    mockUseAcpAgents.mockReturnValue({
      agents: MANY_AGENTS.map((type) => agent(type)),
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector defaultAgentType="claude_code" onSelect={() => {}} />
    )
    expect(pills(container)).toHaveLength(MANY_AGENTS.length)
    expect(screen.queryByLabelText(/More agents/)).not.toBeInTheDocument()
  })

  it("collapses the agents that don't fit into the more popover", () => {
    // 300px of room, 38px per icon-only pill, 46px for the selected one
    // (38 + the 8px its wider padding adds; the label measures 0 in jsdom) and
    // 32px for the ⋯ button leaves room for 5 of the 12 unselected agents.
    stubLayout()
    mockUseAcpAgents.mockReturnValue({
      agents: MANY_AGENTS.map((type) => agent(type)),
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector defaultAgentType="claude_code" onSelect={() => {}} />
    )
    expect(pills(container)).toHaveLength(6)
    expect(screen.getByLabelText("More agents (7)")).toBeInTheDocument()
  })

  it("measures in layout px, so a CSS transform can't skew the fit", () => {
    // The selector renders inside canvas cards, which the board scales. Screen
    // rects shrink with that scale; `scrollWidth` — the selected label's
    // natural width, a term in the very same sum — does not. Mixing the two
    // collapses the row at any zoom below 100% and puts the droplet somewhere
    // its pill isn't.
    //
    // The label width is what makes this test bite: with jsdom's default
    // `scrollWidth` of 0 the mismatched term vanishes and both unit systems
    // happen to cut at the same pill. Give the label a real width and the two
    // disagree loudly — 6 pills measured in layout px, 2 measured in a
    // 60%-scaled world.
    stubLayout()
    vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockReturnValue(90)
    const scale = 0.6
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
      function (this: HTMLElement) {
        const slot = this.dataset.slot
        const width =
          slot === "agent-selector"
            ? 300 * scale
            : slot === "agent-pill"
              ? 38 * scale
              : slot === "agent-selector-more"
                ? 32 * scale
                : 0
        return { width, height: 32 * scale, left: 0, top: 0 } as DOMRect
      }
    )
    mockUseAcpAgents.mockReturnValue({
      agents: MANY_AGENTS.map((type) => agent(type)),
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector defaultAgentType="claude_code" onSelect={() => {}} />
    )
    // 300 - (38 + 8 + 90) - 32 = 132 → 3 more pills fit, plus the selected one.
    expect(pills(container)).toHaveLength(4)
  })

  it("keeps the selected agent in the row even when it sits past the cut", () => {
    // Regression guard for the whole point of the overflow design: an agent
    // picked out of the popover must not vanish into it. It lands at the end
    // of the row instead, still wearing the droplet.
    stubLayout()
    mockUseAcpAgents.mockReturnValue({
      agents: MANY_AGENTS.map((type) => agent(type)),
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector defaultAgentType="cursor" onSelect={() => {}} />
    )
    const row = pills(container)
    expect(row).toHaveLength(6)
    const selected = row[row.length - 1]
    expect(selected).toHaveAttribute("aria-pressed", "true")
    expect(selected).toHaveTextContent(getAgentLabel("cursor"))
  })

  it("selects a collapsed agent from the more popover", async () => {
    stubLayout()
    mockUseAcpAgents.mockReturnValue({
      agents: MANY_AGENTS.map((type) => agent(type)),
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    const { container } = renderWithIntl(
      <AgentSelector defaultAgentType="claude_code" onSelect={onSelect} />
    )
    // `deepseek` is last in THIS fixture (which is deliberately a fixed list,
    // not `ALL_AGENT_TYPES` — the overflow count below is asserted exactly), so
    // it is certainly one of the collapsed ones and has no pill to click.
    const label = getAgentLabel("deepseek")
    expect(
      pills(container).some((pill) => pill.textContent?.includes(label))
    ).toBe(false)

    fireEvent.click(screen.getByLabelText("More agents (7)"))
    // Queried by slot, not by accessible name: each AgentIcon carries an SVG
    // <title> with the same agent name, so a role+name lookup sees it twice.
    await waitFor(() => {
      expect(
        document.querySelectorAll('[data-slot="agent-option"]').length
      ).toBe(7)
    })
    const option = Array.from(
      document.querySelectorAll('[data-slot="agent-option"]')
    ).find((el) => el.textContent?.includes(label))
    expect(option).toBeDefined()
    fireEvent.click(option as Element)
    expect(onSelect).toHaveBeenCalledWith("deepseek")
  })

  it("marks the agents that weren't found, in the row and in the popover", async () => {
    stubLayout()
    // None has a known version here, which says nothing about being there.
    mockUseAcpAgents.mockReturnValue({
      agents: MANY_AGENTS.map((type) => agent(type)),
      fresh: true,
      refresh: async () => {},
    })
    found.snapshots = [notInstalled("codex"), notInstalled("deepseek")]
    const { container } = renderWithIntl(
      <AgentSelector defaultAgentType="claude_code" onSelect={() => {}} />
    )
    await act(async () => {})
    expect(
      pills(container)
        .filter((pill) => pill.querySelector(".bg-amber-500"))
        .map((pill) => pill.textContent)
    ).toEqual([expect.stringContaining(getAgentLabel("codex"))])

    fireEvent.click(screen.getByLabelText("More agents (7)"))
    const hint = enMessages.Folder.chat.agentSelector.notInstalled
    await waitFor(() =>
      expect(
        Array.from(
          document.querySelectorAll<HTMLElement>('[data-slot="agent-option"]'),
          (option) => option.title
        ).filter(Boolean)
      ).toEqual([`${getAgentLabel("deepseek")} · ${hint}`])
    )
  })

  it("notifies onAgentsLoaded with the current agent list", async () => {
    const codex = agent("codex")
    mockUseAcpAgents.mockReturnValue({
      agents: [codex],
      fresh: true,
      refresh: async () => {},
    })
    const onAgentsLoaded = vi.fn()
    renderWithIntl(
      <AgentSelector
        defaultAgentType="codex"
        onSelect={() => {}}
        onAgentsLoaded={onAgentsLoaded}
      />
    )
    await waitFor(() => {
      expect(onAgentsLoaded).toHaveBeenCalled()
    })
    const calls = onAgentsLoaded.mock.calls
    const lastCall = calls[calls.length - 1]?.[0]
    expect(lastCall).toEqual([codex])
  })

  it("keeps custom accounts reachable by name in the overflow menu", async () => {
    stubLayout()
    const custom = [2, 3, 4, 5].map((slot) =>
      agent(`custom:claude-code-${slot}`, { name: `Review seat ${slot}` })
    )
    setCustomAgentDisplay(
      custom.map((a) => ({ agentType: a.agent_type, name: a.name }))
    )
    mockUseAcpAgents.mockReturnValue({
      agents: [...MANY_AGENTS.map((type) => agent(type)), ...custom],
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    renderWithIntl(
      <AgentSelector defaultAgentType="claude_code" onSelect={onSelect} />
    )
    fireEvent.click(screen.getByLabelText("More agents (11)"))
    await waitFor(() =>
      expect(
        document.querySelectorAll('[data-slot="agent-option"]')
      ).toHaveLength(11)
    )
    for (const account of custom) {
      expect(
        Array.from(
          document.querySelectorAll('[data-slot="agent-option"]')
        ).some((el) => el.textContent?.includes(account.name))
      ).toBe(true)
    }
    const option = Array.from(
      document.querySelectorAll('[data-slot="agent-option"]')
    ).find((el) => el.textContent?.includes("Review seat 5"))!
    fireEvent.click(option)
    expect(onSelect).toHaveBeenCalledWith("custom:claude-code-5")
    setCustomAgentDisplay([])
  })
})

/**
 * Motion's `Reorder` decides a swap from each item's box as it measures it, which
 * is `getBoundingClientRect` — so, unlike the fit math above, the rect IS the
 * thing to stub here. Each pill is 38px wide on a 40px pitch, placed by its
 * current DOM position so a swap moves its box with it.
 */
function stubPillRects({ rtl = false }: { rtl?: boolean } = {}) {
  return vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      if (this.dataset.slot !== "agent-pill" || !this.parentElement) {
        return new DOMRect(0, 0, 0, 0)
      }
      const all = Array.from(
        this.parentElement.querySelectorAll('[data-slot="agent-pill"]')
      )
      const index = all.indexOf(this)
      // Right to left, the first pill in the DOM is the rightmost on screen.
      const slot = rtl ? all.length - 1 - index : index
      return new DOMRect(slot * 40, 0, 38, 30)
    })
}

/**
 * jsdom doesn't inherit `direction` down the tree. Resolve it the way CSS
 * does, from the nearest ancestor that sets it inline, so the selector can
 * read its row's real direction.
 */
function stubInheritedDirection() {
  const original = window.getComputedStyle.bind(window)
  return vi
    .spyOn(window, "getComputedStyle")
    .mockImplementation((el: Element, pseudo?: string | null) => {
      const style = original(el, pseudo)
      let node: Element | null = el
      while (node && !(node as HTMLElement).style?.direction) {
        node = node.parentElement
      }
      const direction = (node as HTMLElement | null)?.style.direction || "ltr"
      return new Proxy(style, {
        get: (target, key) =>
          key === "direction" ? direction : Reflect.get(target, key, target),
      })
    })
}

// jsdom has no `PointerEvent` constructor; Motion reads only the fields a
// `MouseEvent` carries (see `motion-drag-end-contract.test.tsx`).
const pointer = (type: string, clientX: number) =>
  new MouseEvent(type, { bubbles: true, cancelable: true, clientX, clientY: 5 })

/**
 * Press a pill, sweep the pointer `distance` px to the right in steps, release,
 * and deliver the click a real release produces. The steps are spaced out in
 * time because `Reorder` only swaps on a non-zero velocity.
 */
async function dragPill(pill: Element, distance: number) {
  await act(async () => {
    pill.dispatchEvent(pointer("pointerdown", 10))
  })
  for (let moved = 20; moved <= distance; moved += 20) {
    await act(async () => {
      window.dispatchEvent(pointer("pointermove", 10 + moved))
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
  }
  await act(async () => {
    pill.dispatchEvent(pointer("pointerup", 10 + distance))
    pill.dispatchEvent(pointer("click", 10 + distance))
  })
  // `onDragEnd` arrives on the frame after the release.
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 50))
  })
}

function rowOrder(container: HTMLElement) {
  return pills(container).map((el) => el.getAttribute("data-agent-type"))
}

describe("AgentSelector drag to reorder", () => {
  it("saves the whole agent order, disabled agents in their slots", async () => {
    stubPillRects()
    const refresh = vi.fn(async () => {})
    mockUseAcpAgents.mockReturnValue({
      agents: [
        agent("claude_code"),
        agent("gemini", { enabled: false }),
        agent("codex"),
        agent("cline"),
      ],
      fresh: true,
      refresh,
    })
    const onSelect = vi.fn()
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={onSelect}
        onFallback={vi.fn()}
      />
    )
    expect(rowOrder(container)).toEqual(["claude_code", "codex", "cline"])

    await dragPill(pills(container)[0], 60)

    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(1))
    // The backend writes `sort_order = index` for the types it is given only,
    // so the disabled agent has to be in the list, in its own slot.
    expect(mockReorder).toHaveBeenCalledWith([
      "codex",
      "gemini",
      "claude_code",
      "cline",
    ])
    await waitFor(() => expect(refresh).toHaveBeenCalled())
    // The release's click belongs to the drag, not to a pick.
    expect(onSelect).not.toHaveBeenCalled()
  })

  it("keeps the dropped order on screen while it is being saved", async () => {
    stubPillRects()
    // Settled at the end: saves are queued app-wide, so a save left pending
    // forever would hold back every later test's.
    let finishSave: () => void = () => {}
    mockReorder.mockReturnValue(
      new Promise<void>((resolve) => {
        finishSave = resolve
      })
    )
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={vi.fn()}
        onFallback={vi.fn()}
      />
    )

    await dragPill(pills(container)[0], 60)

    await waitFor(() => expect(mockReorder).toHaveBeenCalled())
    expect(rowOrder(container)).toEqual(["codex", "claude_code", "cline"])
    await act(async () => {
      finishSave()
    })
  })

  it("puts the old order back and says so when the save fails", async () => {
    stubPillRects()
    mockReorder.mockRejectedValue(new Error("disk full"))
    const refresh = vi.fn(async () => {})
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh,
    })
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={vi.fn()}
        onFallback={vi.fn()}
      />
    )
    vi.spyOn(console, "error").mockImplementation(() => {})

    await dragPill(pills(container)[0], 60)

    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith("Failed to save Agent order", {
        description: "disk full",
      })
    )
    // The backend writes row by row with no transaction, so a failed save may
    // have stored part of the order: reload what is actually there.
    await waitFor(() => expect(refresh).toHaveBeenCalled())
    expect(rowOrder(container)).toEqual(["claude_code", "codex", "cline"])
  })

  it("saves a second drop only after the first save has finished", async () => {
    stubPillRects()
    let finishFirst: () => void = () => {}
    mockReorder.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        finishFirst = resolve
      })
    )
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={vi.fn()}
        onFallback={vi.fn()}
      />
    )

    await dragPill(pills(container)[0], 60)
    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(1))
    expect(rowOrder(container)).toEqual(["codex", "claude_code", "cline"])

    // A second drop while the first is still being written: its save waits.
    await dragPill(pills(container)[0], 60)
    expect(rowOrder(container)).toEqual(["claude_code", "codex", "cline"])
    expect(mockReorder).toHaveBeenCalledTimes(1)

    await act(async () => {
      finishFirst()
    })
    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(2))
    expect(mockReorder).toHaveBeenLastCalledWith([
      "claude_code",
      "codex",
      "cline",
    ])
  })

  it("queues a drop in another selector behind a save still in flight", async () => {
    stubPillRects()
    let finishFirst: () => void = () => {}
    mockReorder.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        finishFirst = resolve
      })
    )
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <>
        <div data-testid="first">
          <AgentSelector
            defaultAgentType="claude_code"
            onSelect={vi.fn()}
            onFallback={vi.fn()}
          />
        </div>
        <div data-testid="second">
          <AgentSelector
            defaultAgentType="claude_code"
            onSelect={vi.fn()}
            onFallback={vi.fn()}
          />
        </div>
      </>
    )
    const first = container.querySelector('[data-testid="first"]')!
    const second = container.querySelector('[data-testid="second"]')!

    await dragPill(pills(first as HTMLElement)[0], 60)
    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(1))

    await dragPill(pills(second as HTMLElement)[1], 60)
    expect(mockReorder).toHaveBeenCalledTimes(1)

    await act(async () => {
      finishFirst()
    })
    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(2))
  })

  it("saves nothing for an unmoved drop when the registry changed mid-drag", async () => {
    stubPillRects()
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    // A fresh element per render: handing React the same element back would
    // let it skip the selector, and the new registry would never reach it.
    const onSelect = vi.fn()
    const ui = () => (
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={onSelect}
        onFallback={vi.fn()}
      />
    )
    const { container, rerender } = renderWithIntl(ui())
    const pill = pills(container)[0]

    await act(async () => {
      pill.dispatchEvent(pointer("pointerdown", 10))
    })
    // Past the drag threshold, short of the neighbour's centre: no swap.
    for (const x of [20, 30]) {
      await act(async () => {
        window.dispatchEvent(pointer("pointermove", x))
        await new Promise((resolve) => setTimeout(resolve, 20))
      })
    }
    // Settings (or another window) reorders the registry under the drag.
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("codex"), agent("claude_code"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        {ui()}
      </NextIntlClientProvider>
    )
    await act(async () => {
      pill.dispatchEvent(pointer("pointerup", 30))
      pill.dispatchEvent(pointer("click", 30))
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50))
    })

    // The row was left as it was: the old order must not be written back.
    expect(mockReorder).not.toHaveBeenCalled()
    expect(rowOrder(container)).toEqual(["codex", "claude_code", "cline"])
  })

  it("swaps with the neighbour the pill passes on screen, right to left", async () => {
    stubPillRects({ rtl: true })
    stubInheritedDirection()
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const { container } = render(
      <NextIntlClientProvider locale="ar" messages={enMessages}>
        <div style={{ direction: "rtl" }}>
          <AgentSelector
            defaultAgentType="claude_code"
            onSelect={vi.fn()}
            onFallback={vi.fn()}
          />
        </div>
      </NextIntlClientProvider>
    )
    // DOM order runs right to left on screen: cline is the leftmost pill.
    // Dragging it right passes codex, its neighbour on screen.
    await dragPill(pills(container)[2], 60)

    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(1))
    expect(mockReorder).toHaveBeenCalledWith(["claude_code", "cline", "codex"])
  })

  it("follows the row's own direction, not the page's", async () => {
    // The canvas (React Flow) lays its subtree out left to right even when
    // the app around it is in Arabic.
    stubPillRects()
    stubInheritedDirection()
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const { container } = render(
      <NextIntlClientProvider locale="ar" messages={enMessages}>
        <div style={{ direction: "rtl" }}>
          <div style={{ direction: "ltr" }}>
            <AgentSelector
              defaultAgentType="claude_code"
              onSelect={vi.fn()}
              onFallback={vi.fn()}
            />
          </div>
        </div>
      </NextIntlClientProvider>
    )

    await dragPill(pills(container)[1], 60)

    await waitFor(() => expect(mockReorder).toHaveBeenCalledTimes(1))
    expect(mockReorder).toHaveBeenCalledWith(["claude_code", "cline", "codex"])
  })

  it("saves nothing when the pill is dropped back in its own slot", async () => {
    stubPillRects()
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={onSelect}
        onFallback={vi.fn()}
      />
    )

    // Past Motion's 3px threshold, short of the next pill's centre.
    await dragPill(pills(container)[1], 20)

    expect(mockReorder).not.toHaveBeenCalled()
    expect(onSelect).not.toHaveBeenCalled()
    // A click after the drag has settled is an ordinary pick again.
    fireEvent.click(pills(container)[1])
    expect(onSelect).toHaveBeenCalledWith("codex")
  })

  it("doesn't drag on a touch screen, so a drifting tap still picks", async () => {
    stubPillRects()
    pointerKind.coarse = true
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const onSelect = vi.fn()
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={onSelect}
        onFallback={vi.fn()}
      />
    )

    await dragPill(pills(container)[1], 60)

    expect(mockReorder).not.toHaveBeenCalled()
    expect(rowOrder(container)).toEqual(["claude_code", "codex", "cline"])
    expect(onSelect).toHaveBeenCalledWith("codex")
  })

  it("doesn't drag while the selector is disabled", async () => {
    stubPillRects()
    mockUseAcpAgents.mockReturnValue({
      agents: [agent("claude_code"), agent("codex"), agent("cline")],
      fresh: true,
      refresh: async () => {},
    })
    const { container } = renderWithIntl(
      <AgentSelector
        defaultAgentType="claude_code"
        onSelect={vi.fn()}
        onFallback={vi.fn()}
        disabled
      />
    )

    await dragPill(pills(container)[0], 60)

    expect(mockReorder).not.toHaveBeenCalled()
    expect(rowOrder(container)).toEqual(["claude_code", "codex", "cline"])
  })
})
