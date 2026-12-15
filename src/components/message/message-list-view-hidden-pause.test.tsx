/**
 * Hidden transcripts (background tabs, covered workspaces, minimized windows)
 * pause store subscriptions, elapsed/speed timers, and infinite CSS animations
 * while keeping the runtime store and background turns intact, then catch up
 * synchronously on the first visible render.
 */
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { act, cleanup, render, renderHook } from "@testing-library/react"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { LiveMessage } from "@/contexts/acp-connections-context"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import type { DbConversationDetail, MessageTurn } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"
import type { ThreadRenderItem } from "./message-list-view"

const { stableT, stats, shell } = vi.hoisted(() => ({
  shell: {
    auxPanel: null as null | { isOpen: boolean; activeTab: string },
    route: null as null | { isConversations: boolean },
  },
  stableT: (key: string) => key,
  stats: {
    rendersByCid: new Map<number, number>(),
    lastItemsByCid: new Map<number, ThreadRenderItem[]>(),
    threadResizes: [] as unknown[],
  },
}))

vi.mock("next-intl", async (importOriginal) => {
  const actual = await importOriginal<typeof import("next-intl")>()
  return {
    ...actual,
    useTranslations: () => stableT,
    useLocale: () => "en",
  }
})
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  getFolderConversation: vi.fn(() => new Promise(() => {})),
  getFolderConversationTurns: vi.fn(),
  getFolderConversationOutline: vi.fn(() => new Promise(() => {})),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    items,
    prependScopeKey,
  }: {
    items: ThreadRenderItem[]
    prependScopeKey?: number
  }) => {
    const cid = prependScopeKey ?? -1
    stats.rendersByCid.set(cid, (stats.rendersByCid.get(cid) ?? 0) + 1)
    stats.lastItemsByCid.set(cid, items)
    return null
  },
}))
vi.mock("@/components/ai-elements/message-thread", () => ({
  MessageThread: ({
    children,
    resize,
  }: {
    children: ReactNode
    resize?: unknown
  }) => {
    stats.threadResizes.push(resize)
    return <div>{children}</div>
  },
  MessageThreadScrollButton: () => null,
}))
vi.mock("use-stick-to-bottom", () => ({
  useStickToBottomContext: () => ({ scrollToBottom: () => {} }),
}))
vi.mock("@/components/chat/agent-plan-overlay", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/chat/agent-plan-overlay")
  >()),
  AgentPlanOverlay: () => null,
}))
vi.mock("@/components/chat/sub-agent-overlay", () => ({
  SubAgentOverlay: () => null,
}))
vi.mock("@/components/message/session-viewer-host", () => ({
  SessionViewerHost: ({ children }: { children: ReactNode }) => <>{children}</>,
}))
vi.mock("@/components/message/selection-action-bubble", () => ({
  SelectionActionBubble: () => null,
}))
vi.mock("@/components/message/use-transcript-known-invocations", () => ({
  useTranscriptKnownInvocations: () => null,
}))
vi.mock("@/hooks/use-model-labels", () => ({
  useModelLabels: () => (id: string | null | undefined) => id ?? null,
}))
vi.mock("@/hooks/use-appearance", () => ({
  useChatAnimationsEnabled: () => true,
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => "page",
}))
vi.mock("@/contexts/workspace-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/workspace-context")>()),
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))

vi.mock("@/contexts/aux-panel-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/aux-panel-context")>()),
  useOptionalAuxPanelContext: () => shell.auxPanel,
  useOptionalAuxPanelTabs: () => shell.auxPanel,
}))
vi.mock("@/contexts/workbench-route-context", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/contexts/workbench-route-context")
  >()),
  useOptionalWorkbenchRoute: () => shell.route,
}))

import { MessageListView } from "./message-list-view"
import { useLiveElapsed } from "./activity/use-live-elapsed"

function makeSession(cid: number): ConversationRuntimeSession {
  const turns: MessageTurn[] = [
    {
      id: `u-${cid}`,
      role: "user",
      blocks: [{ type: "text", text: `Prompt ${cid}` }],
      timestamp: new Date(1_700_000_000_000).toISOString(),
    },
  ]
  const detail: DbConversationDetail = {
    summary: {
      id: cid,
      folder_id: 1,
      agent_type: "claude_code",
      title: `Session ${cid}`,
      title_locked: false,
      status: "in_progress",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: `ext-${cid}`,
      message_count: turns.length,
      child_count: 0,
      created_at: turns[0].timestamp,
      updated_at: turns[0].timestamp,
      pinned_at: null,
    },
    turns,
    session_stats: null,
  }
  return {
    conversationId: cid,
    externalId: `ext-${cid}`,
    dbConversationId: cid,
    detail,
    detailLoading: false,
    detailError: null,
    acpLoadError: null,
    localTurns: [],
    backgroundTurns: [],
    pendingBackgroundSettlements: [],
    pendingCancelledTurnReports: null,
    optimisticTurns: [],
    liveMessage: null,
    syncState: "idle",
    activeTurnToken: null,
    lastTurnOwned: false,
    liveOwnsActiveTurn: false,
    delegationKickoffText: null,
    sessionStats: null,
    historyAssistantBaseline: null,
    batchBoundaryIndex: null,
    batchBoundaryPrefixHash: null,
    loadingOlderTurns: false,
    olderTurnsPrependEpoch: 0,
    pendingOutOfTurnContent: false,
    pendingCleanup: false,
  }
}

function setDocumentVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: state,
  })
  document.dispatchEvent(new Event("visibilitychange"))
}

describe("hidden transcript pause", () => {
  beforeEach(() => {
    resetConversationRuntimeStore()
    stats.rendersByCid.clear()
    stats.lastItemsByCid.clear()
    stats.threadResizes.length = 0
    shell.auxPanel = null
    shell.route = null
  })

  afterEach(() => {
    cleanup()
    resetConversationRuntimeStore()
    delete (document as { visibilityState?: DocumentVisibilityState })
      .visibilityState
    vi.useRealTimers()
  })

  it("renders zero updates for 6 hidden tabs while streaming, and catches up immediately on switch", () => {
    const cids = [1, 2, 3, 4, 5, 6, 7]
    useConversationRuntimeStore.setState({
      byConversationId: new Map(cids.map((cid) => [cid, makeSession(cid)])),
    })

    const renderTabs = (activeCid: number) => (
      <div>
        {cids.map((cid) => {
          const visible = cid === activeCid
          return (
            <OverlayHostHiddenProvider key={cid} hidden={!visible}>
              <MessageListView
                conversationId={cid}
                agentType="claude_code"
                availableCommands={[]}
                connStatus="prompting"
                isActive={visible}
                isVisible={visible}
              />
            </OverlayHostHiddenProvider>
          )
        })}
      </div>
    )

    const { rerender } = render(renderTabs(1))
    stats.rendersByCid.clear()

    const actions = useConversationRuntimeStore.getState().actions
    for (let step = 1; step <= 25; step++) {
      act(() => {
        for (const cid of cids) {
          const lm: LiveMessage = {
            id: `live-${cid}`,
            role: "assistant",
            content: [{ type: "text", text: `session ${cid} chunk ${step}` }],
            startedAt: 1_700_000_010_000,
          }
          actions.setLiveMessage(cid, lm, true)
        }
      })
    }

    // Active visible tab got all 25 batches; every hidden tab got ZERO.
    expect(stats.rendersByCid.get(1)).toBe(25)
    for (const cid of cids.slice(1)) {
      expect(stats.rendersByCid.get(cid) ?? 0).toBe(0)
    }

    // Switching to hidden tab 4 catches up synchronously on its first render.
    rerender(renderTabs(4))
    const tab4Items = stats.lastItemsByCid.get(4) ?? []
    const lastTurn = tab4Items[tab4Items.length - 1]
    expect(lastTurn?.kind).toBe("turn")
    if (lastTurn?.kind === "turn") {
      expect(lastTurn.group.parts).toEqual([
        { type: "text", text: "session 4 chunk 25" },
      ])
    }
  })

  it("pauses even the active tab when the window is hidden and catches up on return", () => {
    useConversationRuntimeStore.setState({
      byConversationId: new Map([[1, makeSession(1)]]),
    })
    render(
      <MessageListView
        conversationId={1}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="prompting"
        isActive
        isVisible
      />
    )
    stats.rendersByCid.clear()

    act(() => setDocumentVisibility("hidden"))
    stats.rendersByCid.clear()

    const actions = useConversationRuntimeStore.getState().actions
    act(() => {
      for (let i = 1; i <= 10; i++) {
        actions.setLiveMessage(
          1,
          {
            id: "live-1",
            role: "assistant",
            content: [{ type: "text", text: `hidden-win-${i}` }],
            startedAt: 1_700_000_010_000,
          },
          true
        )
      }
    })
    expect(stats.rendersByCid.get(1) ?? 0).toBe(0)

    act(() => setDocumentVisibility("visible"))
    const items = stats.lastItemsByCid.get(1) ?? []
    const last = items[items.length - 1]
    expect(last?.kind).toBe("turn")
    if (last?.kind === "turn") {
      expect(last.group.parts).toEqual([
        { type: "text", text: "hidden-win-10" },
      ])
    }
  })

  it("pauses useLiveElapsed ticks inside OverlayHostHiddenProvider without losing start time", () => {
    vi.useFakeTimers()
    vi.setSystemTime(100_000)
    let hidden = false
    let renders = 0

    const { result, rerender } = renderHook(
      () => {
        renders += 1
        return useLiveElapsed("step-hidden-test", true)
      },
      {
        wrapper: ({ children }: { children: ReactNode }) => (
          <OverlayHostHiddenProvider hidden={hidden}>
            {children}
          </OverlayHostHiddenProvider>
        ),
      }
    )

    act(() => {
      vi.advanceTimersByTime(3_000)
    })
    expect(result.current).toBe(3_000)

    hidden = true
    rerender()
    const rendersWhileHidden = renders

    act(() => {
      vi.advanceTimersByTime(12_000)
    })
    expect(renders).toBe(rendersWhileHidden)

    hidden = false
    rerender()
    expect(result.current).toBe(15_000)
  })

  it("keeps feeding an on-screen Session Details panel, but not one a full-page route collapsed", () => {
    useConversationRuntimeStore.setState({
      byConversationId: new Map([[1, makeSession(1)]]),
    })
    shell.auxPanel = { isOpen: true, activeTab: "session_details" }
    shell.route = { isConversations: true }
    // Covered workspace surface (files maximized / full-page route).
    const view = () => (
      <OverlayHostHiddenProvider hidden>
        <MessageListView
          conversationId={1}
          agentType="claude_code"
          availableCommands={[]}
          connStatus="prompting"
          isActive
          isVisible
          insightsInSidebar
        />
      </OverlayHostHiddenProvider>
    )
    const stream = (text: string) =>
      act(() => {
        useConversationRuntimeStore.getState().actions.setLiveMessage(
          1,
          {
            id: "live-1",
            role: "assistant",
            content: [{ type: "text", text }],
            startedAt: 1_700_000_010_000,
          },
          true
        )
      })

    const { rerender } = render(view())
    stats.rendersByCid.clear()
    stream("files maximized")
    expect(stats.rendersByCid.get(1) ?? 0).toBe(1)

    // Tasks route: the panel is collapsed though the user's `isOpen` stays.
    shell.route = { isConversations: false }
    rerender(view())
    stats.rendersByCid.clear()
    stream("tasks route")
    expect(stats.rendersByCid.get(1) ?? 0).toBe(0)
  })

  it("snaps (not springs) to what streamed while held, then goes back to smooth", () => {
    vi.useFakeTimers()
    useConversationRuntimeStore.setState({
      byConversationId: new Map([[1, makeSession(1)]]),
    })
    const view = (visible: boolean) => (
      <MessageListView
        conversationId={1}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="prompting"
        isActive={visible}
        isVisible={visible}
      />
    )
    const lastResize = () => stats.threadResizes[stats.threadResizes.length - 1]

    const { rerender } = render(view(true))
    expect(lastResize()).not.toBe("instant")

    rerender(view(false))
    act(() => {
      useConversationRuntimeStore.getState().actions.setLiveMessage(
        1,
        {
          id: "live-1",
          role: "assistant",
          content: [{ type: "text", text: "streamed while hidden" }],
          startedAt: 1_700_000_010_000,
        },
        true
      )
    })

    rerender(view(true))
    expect(lastResize()).toBe("instant")

    act(() => {
      vi.advanceTimersByTime(100)
    })
    expect(lastResize()).not.toBe("instant")
  })

  it("pauses infinite animations and stops spinners in hidden tabs without pausing one-shot animationend rules", () => {
    const css = readFileSync(
      resolve(process.cwd(), "src/app/globals.css"),
      "utf8"
    )
    const start = css.indexOf(
      ".conversation-tab-hidden .activity-shimmer-light::before"
    )
    expect(start).toBeGreaterThan(-1)
    const rule = css.slice(start, css.indexOf("}", start) + 1)
    expect(rule).toContain(
      ".conversation-tab-hidden .codeg-composer-flow-ring::before"
    )
    expect(rule).toContain("animation-play-state: paused !important;")
    // Spinners are stopped with `animation-name: none` (not `paused`) so
    // hidden tabs drop Chromium's visibility:hidden main-thread fallback AND
    // restart cleanly on the shared phase when re-stamped on reveal.
    const stopDecl = css.indexOf("animation-name: none !important;")
    expect(stopDecl).toBeGreaterThan(-1)
    const spinSelector = css
      .slice(css.lastIndexOf("}", stopDecl) + 1, stopDecl)
      .replace(/\/\*[\s\S]*?\*\//g, "")
    expect(spinSelector).toContain(".conversation-tab-hidden")
    // Every class a phase-stamped spinner turns with (SyncedSpinner,
    // RailIcon / TurningRing, WorkPill): one left running while hidden would
    // be shifted off its turn by the reveal re-stamp.
    const stopped = spinSelector
      .slice(spinSelector.indexOf(":is(") + 4, spinSelector.lastIndexOf(")"))
      .split(",")
      .map((s) => s.trim())
    expect(stopped).toEqual(
      expect.arrayContaining([
        ".animate-spin",
        ".motion-safe\\:animate-spin",
        ".motion-spin",
        ".motion-spin-small",
      ])
    )
    // A hidden window renders nothing anyway: nothing app-wide is paused.
    expect(css).not.toContain("data-window-hidden")
    // Must never blanket-pause or blanket-stop every element under
    // .conversation-tab-hidden (one-shot rail growth and collapsible exit
    // animations listen for animationend).
    expect(css).not.toMatch(
      /\.conversation-tab-hidden\s*\*\s*\{[^}]*(?:animation-play-state|animation-name)/
    )
  })
})
