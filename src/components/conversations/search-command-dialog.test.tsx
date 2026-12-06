import { act, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { SearchCommandDialog } from "./search-command-dialog"
import enMessages from "@/i18n/messages/en.json"

// The active folder and its conversations, per test: the agent filter chips
// only render once the folder holds more than one agent type.
const workspace = vi.hoisted(() => ({
  activeFolderId: null as number | null,
  conversations: [] as { folder_id: number; agent_type: string }[],
}))

vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))

vi.mock("@/lib/api", () => ({
  listAllConversations: vi.fn(async () => []),
}))

vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: vi.fn() }),
}))

vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ openConversations: vi.fn() }),
  useOptionalWorkbenchRoute: () => ({
    openConversations: vi.fn(),
    isConversations: true,
  }),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
  useOptionalWorkspaceActions: () => ({
    openFilePreview: vi.fn(),
    openBrowserTab: vi.fn(),
  }),
}))

// The browser group is offered from here; the focus tests below want the list
// without it, so it starts unavailable.
const browserMock = vi.hoisted(() => ({ available: false }))
vi.mock("@/lib/browser/use-browser-capabilities", () => ({
  useBrowserCapabilities: () => ({ available: browserMock.available }),
}))
vi.mock("@/lib/browser/browser-api", () => ({
  browserListTabs: vi.fn(async () => []),
}))

vi.mock("@/contexts/aux-panel-context", () => ({
  useAuxPanelContext: () => ({ revealInFileTree: vi.fn() }),
  useOptionalAuxPanelContext: () => null,
}))

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({
    activeFolder: null,
    activeFolderId: workspace.activeFolderId,
  }),
}))

vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (selector: (s: unknown) => unknown) =>
    selector({ conversations: workspace.conversations }),
}))

const fileTree = vi.hoisted(() => ({ reset: vi.fn() }))

vi.mock("@/hooks/use-file-tree", () => ({
  useFileTree: () => ({ allFiles: [], loading: false, reset: fileTree.reset }),
}))

function dialog(open: boolean) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SearchCommandDialog open={open} onOpenChange={() => {}} />
    </NextIntlClientProvider>
  )
}

function renderDialog() {
  return render(dialog(true))
}

describe("SearchCommandDialog focus", () => {
  beforeEach(() => {
    workspace.activeFolderId = null
    workspace.conversations = []
    fileTree.reset.mockReset()
  })

  it("opens with the cursor in the search box, so typing searches", async () => {
    const user = userEvent.setup()
    renderDialog()

    const input = await screen.findByPlaceholderText(
      enMessages.Folder.search.placeholder
    )
    expect(input).toHaveFocus()

    await user.keyboard("auth")
    expect(input).toHaveValue("auth")
  })

  it("keeps the cursor in the search box when switching tabs", async () => {
    const user = userEvent.setup()
    renderDialog()

    await user.click(
      screen.getByRole("button", { name: enMessages.Folder.search.tabFiles })
    )

    expect(
      await screen.findByPlaceholderText(
        enMessages.Folder.search.filePlaceholder
      )
    ).toHaveFocus()
  })

  it("keeps the cursor in the search box when picking an agent filter", async () => {
    workspace.activeFolderId = 1
    workspace.conversations = [
      { folder_id: 1, agent_type: "claude_code" },
      { folder_id: 1, agent_type: "codex" },
    ]
    const user = userEvent.setup()
    renderDialog()

    const input = await screen.findByPlaceholderText(
      enMessages.Folder.search.placeholder
    )
    await user.click(screen.getByRole("button", { name: "Codex" }))
    expect(input).toHaveFocus()

    await user.click(
      screen.getByRole("button", { name: enMessages.Folder.search.allAgents })
    )
    expect(input).toHaveFocus()
  })

  it("pulls the cursor back when the chat composer behind it takes focus", async () => {
    // The composer refocuses itself when an agent turn ends, whether or not
    // the dialog is open over it. The dialog's focus trap must bring the
    // cursor back, or the rest of the query is typed into the composer.
    const composer = document.createElement("textarea")
    document.body.appendChild(composer)
    try {
      const user = userEvent.setup()
      renderDialog()

      const input = await screen.findByPlaceholderText(
        enMessages.Folder.search.placeholder
      )
      act(() => composer.focus())
      expect(input).toHaveFocus()

      await user.keyboard("auth")
      expect(input).toHaveValue("auth")
      expect(composer).toHaveValue("")
    } finally {
      composer.remove()
    }
  })

  it("asks for a native snapshot newer than each opening once it closes", () => {
    const { rerender } = render(dialog(false))
    expect(fileTree.reset).toHaveBeenLastCalledWith(true)
    rerender(dialog(true))
    fileTree.reset.mockClear()
    rerender(dialog(false))
    expect(fileTree.reset).toHaveBeenCalledExactlyOnceWith(true)
  })
})

describe("SearchCommandDialog — going to a page", () => {
  beforeEach(() => {
    workspace.activeFolderId = null
    workspace.conversations = []
    browserMock.available = true
  })

  afterEach(() => {
    browserMock.available = false
  })

  it("offers a browser tab while the list is empty", async () => {
    renderDialog()
    expect(
      await screen.findByText(
        enMessages.Folder.statusBar.quickActions.browserTab
      )
    ).toBeTruthy()
  })

  it("offers to open what reads as an address, and not what does not", async () => {
    const user = userEvent.setup()
    renderDialog()
    const input = await screen.findByPlaceholderText(
      enMessages.Folder.search.placeholder
    )

    // A word is a search, not a host — no address row appears for it.
    await user.type(input, "auth")
    expect(screen.queryByText("https://auth/")).toBeNull()

    await user.clear(input)
    await user.type(input, "example.com")
    // What the tab will actually load, not what was typed.
    expect(await screen.findByText("https://example.com/")).toBeTruthy()
    // And it is not also announced as a search that found nothing.
    expect(screen.queryByText(enMessages.Folder.search.noResults)).toBeNull()
  })

  it("stays out of the list entirely when the browser cannot run here", async () => {
    browserMock.available = false
    renderDialog()
    await screen.findByPlaceholderText(enMessages.Folder.search.placeholder)
    expect(
      screen.queryByText(enMessages.Folder.statusBar.quickActions.browserTab)
    ).toBeNull()
  })
})
