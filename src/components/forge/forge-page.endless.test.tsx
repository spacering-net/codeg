/**
 * The phone's list: no pager under it, the next page put after the last one as
 * the end comes near. The desktop's pager is `forge-page.test.tsx`'s.
 */
import { act, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ForgeIssueList, ForgeIssueRow } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { useForgeRefreshStore } from "@/stores/forge-refresh-store"

vi.mock("@/lib/api", () => ({
  folderForgeRemote: vi.fn(),
  forgeListIssues: vi.fn(),
  forgeListLabels: vi.fn(),
  forgeTabCount: vi.fn(),
  forgeCheckSummaries: vi.fn(),
  forgeSettingsGet: vi.fn(),
  openSettingsWindow: vi.fn(),
  workTaskLookupBySource: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn().mockResolvedValue(() => {}),
  openUrl: vi.fn(),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ routeId: "forge", setRoute: vi.fn() }),
}))
// The dialogs and the detail panel: closed throughout, bar the new-issue
// dialog, of which only what it answers with matters.
vi.mock("./forge-issue-detail-sheet", () => ({
  ForgeIssueDetailSheet: () => null,
}))
vi.mock("./forge-new-issue-dialog", () => ({
  ForgeNewIssueDialog: ({
    onCreated,
  }: {
    onCreated: (row: ForgeIssueRow) => void
  }) => (
    <button type="button" onClick={() => onCreated(issue(900))}>
      file it
    </button>
  ),
}))
vi.mock("./forge-settings-dialog", () => ({ ForgeSettingsDialog: () => null }))
// The app's scroll area hands its viewport over when idle; this one at once.
vi.mock("@/components/ui/scroll-area", async () => {
  const { useEffect, useRef } = await import("react")
  return {
    ScrollArea: ({
      children,
      onViewportRef,
    }: {
      children: React.ReactNode
      onViewportRef?: (element: HTMLElement | null) => void
    }) => {
      const ref = useRef<HTMLDivElement>(null)
      useEffect(() => {
        onViewportRef?.(ref.current)
        return () => onViewportRef?.(null)
      }, [onViewportRef])
      return (
        <div ref={ref} data-testid="viewport">
          {children}
        </div>
      )
    },
  }
})

import {
  folderForgeRemote,
  forgeCheckSummaries,
  forgeListIssues,
  forgeListLabels,
  forgeSettingsGet,
  forgeTabCount,
  workTaskLookupBySource,
} from "@/lib/api"

import { ForgePage } from "./forge-page"

/** Says once that the end is in view, as a real one does while it stays. */
class FakeIntersectionObserver {
  static live = new Set<FakeIntersectionObserver>()
  private said = false
  constructor(private callback: IntersectionObserverCallback) {}
  observe() {
    FakeIntersectionObserver.live.add(this)
  }
  disconnect() {
    FakeIntersectionObserver.live.delete(this)
  }
  reach() {
    if (this.said) return
    this.said = true
    this.callback(
      [{ isIntersecting: true } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver
    )
  }
}
const watching = () => FakeIntersectionObserver.live.size > 0
/** Scrolls the end of the list into view, once the list is watching for it. */
async function reachEnd() {
  await waitFor(() => expect(watching()).toBe(true))
  await act(async () => {
    for (const observer of [...FakeIntersectionObserver.live]) observer.reach()
  })
}

function issue(number: number): ForgeIssueRow {
  return {
    number,
    title: `item ${number}`,
    body: null,
    state: "open",
    draft: false,
    labels: [],
    author: "octocat",
    author_avatar: null,
    updated_at: null,
    html_url: `https://github.com/o/r/issues/${number}`,
    is_pr: false,
    comments: 0,
  }
}
/** Page `n` of `pages`, two to a page: items 1-2, 3-4, … */
function pageOf(
  n: number,
  pages: number,
  over: Partial<ForgeIssueList> = {}
): ForgeIssueList {
  return {
    rows: [issue(n * 2 - 1), issue(n * 2)],
    page: n,
    per_page: 2,
    total_count: pages * 2,
    reachable_count: null,
    has_next: n < pages,
    incomplete: false,
    ...over,
  }
}
const shown = () =>
  screen.queryAllByText(/^item \d+$/).map((e) => e.textContent)
const asked = () =>
  vi.mocked(forgeListIssues).mock.calls.map(([, query]) => query.page)

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <ForgePage tab="issues" newIssueInChrome />
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  vi.clearAllMocks()
  resetAppWorkspaceStore()
  useForgeRefreshStore.setState({ refresh: null, busy: false, newIssue: null })
  useAppWorkspaceStore.setState({
    folders: [{ id: 1, name: "r", parent_id: null, kind: "regular" }] as never,
  })
  window.localStorage.clear()
  FakeIntersectionObserver.live.clear()
  vi.stubGlobal("IntersectionObserver", FakeIntersectionObserver)
  vi.mocked(folderForgeRemote).mockResolvedValue({
    server_host: "github.com",
    owner_repo: "o/r",
    remote_url: "https://github.com/o/r.git",
    provider: "github",
    supported: true,
  })
  vi.mocked(forgeTabCount).mockResolvedValue(3)
  vi.mocked(workTaskLookupBySource).mockResolvedValue([])
  vi.mocked(forgeCheckSummaries).mockResolvedValue({
    available: false,
    items: [],
  })
  vi.mocked(forgeListLabels).mockResolvedValue({ labels: [], truncated: false })
  vi.mocked(forgeSettingsGet).mockResolvedValue({
    global: { writeback_default: true, scenario_prompts: {} },
    folders: {},
  })
  vi.mocked(forgeListIssues).mockImplementation(async (_folder, query) =>
    pageOf(query.page ?? 1, 3)
  )
})
afterEach(() => vi.unstubAllGlobals())

describe("ForgePage on a phone", () => {
  it("has no pager, and puts each next page after the last until there is none", async () => {
    mount()
    expect(await screen.findByText("item 1")).toBeInTheDocument()
    expect(screen.queryByTestId("forge-footer")).toBeNull()
    expect(asked()).toEqual([1])

    await reachEnd()
    await waitFor(() => expect(shown()).toHaveLength(4))
    // A short page leaves the end in view: it is asked about again.
    await reachEnd()
    await waitFor(() => expect(shown()).toHaveLength(6))
    expect(asked()).toEqual([1, 2, 3])
    expect(watching()).toBe(false)
    expect(screen.queryByRole("status", { name: "Loading…" })).toBeNull()
  })

  it("keeps one row for an item that comes back on the next page", async () => {
    vi.mocked(forgeListIssues).mockImplementation(async (_folder, query) =>
      query.page === 1
        ? pageOf(1, 2)
        : pageOf(2, 2, { rows: [issue(2), issue(3)] })
    )
    mount()
    await screen.findByText("item 1")
    await reachEnd()
    await waitFor(() => expect(shown()).toEqual(["item 1", "item 2", "item 3"]))
  })

  it("goes on past a page with nothing on it", async () => {
    vi.mocked(forgeListIssues).mockImplementation(async (_folder, query) =>
      query.page === 1 ? pageOf(1, 2, { rows: [] }) : pageOf(2, 2)
    )
    mount()
    await reachEnd()
    await waitFor(() => expect(shown()).toEqual(["item 3", "item 4"]))
  })

  it("keeps the list when the next page fails, and asks again only when told to", async () => {
    const user = userEvent.setup()
    mount()
    await screen.findByText("item 1")
    vi.mocked(forgeListIssues).mockRejectedValueOnce(new Error("slow down"))
    await reachEnd()
    expect(await screen.findByText(/slow down/)).toBeInTheDocument()
    expect(shown()).toHaveLength(2)
    expect(watching()).toBe(false)

    await user.click(screen.getByRole("button", { name: "Try again" }))
    await waitFor(() => expect(shown()).toHaveLength(4))
    expect(asked()).toEqual([1, 2, 2])
    expect(screen.queryByText(/slow down/)).toBeNull()
  })

  it("starts over on a reload, and drops a next page still on its way", async () => {
    mount()
    await screen.findByText("item 1")
    let late!: (list: ForgeIssueList) => void
    vi.mocked(forgeListIssues).mockReturnValueOnce(
      new Promise((resolve) => {
        late = resolve
      })
    )
    await reachEnd()
    screen.getByTestId("viewport").scrollTop = 500
    await act(async () => useForgeRefreshStore.getState().refresh?.())
    await act(async () => late(pageOf(2, 3)))
    expect(asked()).toEqual([1, 2, 1])
    expect(shown()).toEqual(["item 1", "item 2"])
    expect(screen.getByTestId("viewport").scrollTop).toBe(0)
    // And it can go on from there.
    await reachEnd()
    await waitFor(() => expect(shown()).toHaveLength(4))
  })

  it("puts a new issue at the head without losing a row off the end", async () => {
    const user = userEvent.setup()
    mount()
    await screen.findByText("item 1")
    await reachEnd()
    await waitFor(() => expect(shown()).toHaveLength(4))
    await act(async () => useForgeRefreshStore.getState().newIssue?.())
    await user.click(screen.getByRole("button", { name: "file it" }))
    expect(shown()).toEqual([
      "item 900",
      "item 1",
      "item 2",
      "item 3",
      "item 4",
    ])
    await reachEnd()
    await waitFor(() => expect(shown()).toHaveLength(7))
    expect(asked()).toEqual([1, 2, 3])
  })
})
