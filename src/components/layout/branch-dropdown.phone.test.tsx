import { cleanup, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  type ReactNode,
  type Ref,
} from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { gitInit, gitListAllBranches, gitMerge } from "@/lib/api"
import type { FolderDetail } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import { BranchDropdown } from "./branch-dropdown"

const git = vi.hoisted(() => ({
  switchToBranch: vi.fn(async () => {}),
  openPushWindow: vi.fn(),
  pull: vi.fn(),
}))

vi.mock("@/hooks/use-appearance", async (original) => ({
  ...(await original<typeof import("@/hooks/use-appearance")>()),
  useZoomLevel: () => ({ zoomLevel: 100, setZoomLevel: () => {} }),
}))
// Neither lays anything out under jsdom: every row, and a viewport at once.
vi.mock("virtua", () => ({
  Virtualizer: forwardRef(function VirtualizerMock(
    props: { children?: ReactNode },
    ref: Ref<{ scrollToIndex: (i: number) => void }>
  ) {
    useImperativeHandle(ref, () => ({ scrollToIndex: vi.fn() }))
    return <>{props.children}</>
  }),
}))
vi.mock("@/components/ui/scroll-area", () => ({
  ScrollArea: ({
    children,
    onViewportRef,
  }: {
    children?: ReactNode
    onViewportRef?: (el: HTMLElement | null) => void
  }) => {
    useEffect(() => {
      onViewportRef?.(document.createElement("div"))
    }, [onViewportRef])
    return <>{children}</>
  },
}))
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  gitInit: vi.fn(async () => {}),
  gitListAllBranches: vi.fn(),
  gitMerge: vi.fn(async () => ({ merged_commits: 1, conflict: null })),
}))
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(async () => () => {}),
  emitEvent: vi.fn(),
}))
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openNewConversationTab: vi.fn() }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ openConversations: vi.fn() }),
}))
vi.mock("@/contexts/git-credential-context", () => ({
  useGitCredential: () => ({ withCredentialRetry: vi.fn() }),
}))
vi.mock("@/hooks/use-switch-to-branch", () => ({
  useSwitchToBranch: () => git.switchToBranch,
}))
vi.mock("@/hooks/use-git-quick-actions", () => ({
  useGitQuickActions: () => ({
    running: false,
    runGitTask: (_label: string, run: () => Promise<unknown>) => run(),
    pull: git.pull,
    fetchAll: vi.fn(),
    updateBranch: vi.fn(),
    reportConflict: vi.fn(),
    openCommitWindow: vi.fn(),
    openPushWindow: git.openPushWindow,
    dialogs: null,
  }),
}))

const LONG = "feature/PLAT-20418-rework-payment-gateway-retries"

const FOLDER: FolderDetail = {
  id: 7,
  name: "repo",
  path: "/repo",
  git_branch: null,
  default_agent_type: null,
  last_opened_at: "2026-01-01T00:00:00Z",
  sort_order: 7,
  color: "blue",
  parent_id: null,
  kind: "regular",
  alias: null,
  group_id: null,
}

async function openSheet(isRepo = true) {
  useAppWorkspaceStore.setState({
    gitHeads: new Map([
      [
        7,
        {
          is_repo: isRepo,
          branch: isRepo ? "main" : null,
          detached: false,
          short_sha: null,
        },
      ],
    ]),
    branches: new Map(isRepo ? [[7, "main"]] : []),
  })
  const user = userEvent.setup()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <BranchDropdown folder={FOLDER} isChatMode={false} />
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
  await user.click(
    screen.getByRole("button", { name: isRepo ? "main" : "No branch" })
  )
  return {
    user,
    sheet: await screen.findByRole("dialog", { name: "Working branch" }),
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  resetAppWorkspaceStore()
  vi.mocked(gitListAllBranches).mockResolvedValue({
    local: ["main", LONG],
    remote: [],
    worktree_branches: [],
    main_worktree_branch: null,
  })
})
afterEach(() => cleanup())

describe("BranchDropdown on the phone", () => {
  it("lists the branches in a sheet, the keyboard down", async () => {
    const { sheet } = await openSheet()
    expect(sheet).toHaveAttribute("data-slot", "drawer-popup")
    expect(
      await within(sheet).findByRole("option", { name: LONG })
    ).toBeInTheDocument()
    expect(within(sheet).getByRole("combobox")).not.toHaveFocus()
  })

  it("shows a branch's actions as the sheet's second level, in full", async () => {
    const { user, sheet } = await openSheet()
    await user.click(await within(sheet).findByRole("option", { name: LONG }))
    // No bubble beside the list.
    expect(screen.queryByRole("menu")).toBeNull()
    const page = within(sheet).getByRole("group", { name: LONG })
    expect(
      within(page)
        .getAllByRole("button")
        .map((button) => button.textContent)
        .slice(1)
    ).toEqual([
      "Switch to this branch",
      `Merge ${LONG} into main`,
      `Rebase main onto ${LONG}`,
      "Pull code",
      "Push",
      "Delete branch",
    ])

    await user.click(within(page).getByRole("button", { name: "Back" }))
    expect(within(sheet).queryByRole("group", { name: LONG })).toBeNull()
    expect(within(sheet).getByRole("option", { name: LONG })).toBeVisible()
  })

  it("switches, and closes", async () => {
    const { user, sheet } = await openSheet()
    await user.click(await within(sheet).findByRole("option", { name: LONG }))
    await user.click(
      within(sheet).getByRole("button", { name: "Switch to this branch" })
    )
    expect(git.switchToBranch).toHaveBeenCalledWith(
      expect.objectContaining({ branchName: LONG, currentBranch: "main" })
    )
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("asks before a merge, over the page", async () => {
    const { user, sheet } = await openSheet()
    await user.click(await within(sheet).findByRole("option", { name: LONG }))
    await user.click(within(sheet).getByRole("button", { name: /^Merge/ }))
    const confirm = await screen.findByRole("alertdialog")
    await user.click(within(confirm).getByRole("button", { name: "Confirm" }))
    expect(gitMerge).toHaveBeenCalledWith("/repo", LONG)
  })

  it("runs an operation from the top of the list", async () => {
    const { user, sheet } = await openSheet()
    await user.click(
      await within(sheet).findByRole("option", { name: "Pull code" })
    )
    expect(git.pull).toHaveBeenCalled()
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("offers to set up a repository where there is none", async () => {
    const { user, sheet } = await openSheet(false)
    await user.click(
      within(sheet).getByRole("button", { name: "Initialize Git repository" })
    )
    expect(gitInit).toHaveBeenCalledWith("/repo")
  })
})
