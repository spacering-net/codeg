import { act, fireEvent, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { SearchCommandDialog } from "./search-command-dialog"
import {
  BUILDING,
  INDEXED,
  conversationRow,
  fakeServer,
  messageHit,
  titleHit,
  type FakeServer,
} from "./search/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import {
  CONVERSATION_SEARCH_STATUS_EVENT,
  type ConversationSearchHit,
  type ConversationSearchStatus,
} from "@/lib/api/conversation-search"
import type { DbConversationSummary } from "@/lib/types"

interface TestFolder {
  id: number
  name: string
  alias: string | null
  path: string
  kind: string
}

// The active folder and the conversations of the workspace, per test: the
// agent filter chips only render once the scope holds more than one agent
// type.
const workspace = vi.hoisted(() => ({
  activeFolder: null as unknown,
  allFolders: [] as unknown[],
  conversations: [] as unknown[],
}))

const link = vi.hoisted(() => ({ server: null as unknown }))
const openHit = vi.hoisted(() => vi.fn())

vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))

vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  getTransport: () => (link.server as FakeServer).transport,
}))

vi.mock("@/components/conversations/search/use-open-search-hit", () => ({
  useOpenSearchHit: () => openHit,
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))

vi.mock("@/contexts/aux-panel-context", () => ({
  useAuxPanelContext: () => ({ revealInFileTree: vi.fn() }),
  useOptionalAuxPanelContext: () => null,
  useOptionalAuxPanelTabs: () => null,
}))

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolder: workspace.activeFolder }),
}))

vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (selector: (s: unknown) => unknown) =>
    selector(workspace),
}))

const fileTree = vi.hoisted(() => ({
  reset: vi.fn(),
  asked: vi.fn(),
  files: [] as unknown[],
}))

vi.mock("@/hooks/use-file-tree", () => ({
  useFileTree: (options: unknown) => {
    fileTree.asked(options)
    return { allFiles: fileTree.files, loading: false, reset: fileTree.reset }
  },
}))

const text = enMessages.Folder.search
const listText = enMessages.ConversationSearch.list

const CODEG: TestFolder = {
  id: 1,
  name: "codeg",
  alias: null,
  path: "/repo/codeg",
  kind: "regular",
}
const RELAY: TestFolder = {
  id: 2,
  name: "relay",
  alias: null,
  path: "/repo/relay",
  kind: "regular",
}

let server: FakeServer

beforeEach(() => {
  server = fakeServer()
  server.call.mockImplementation(async (command: string) =>
    command === "conversation_search"
      ? { hits: [], more: false, status: INDEXED }
      : []
  )
  link.server = server
  workspace.activeFolder = null
  workspace.allFolders = [CODEG, RELAY]
  workspace.conversations = []
  fileTree.files = []
  fileTree.asked.mockReset()
  fileTree.reset.mockReset()
  openHit.mockReset()
})

function dialog(open: boolean, onOpenChange: (open: boolean) => void) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SearchCommandDialog open={open} onOpenChange={onOpenChange} />
    </NextIntlClientProvider>
  )
}

function renderDialog(onOpenChange: (open: boolean) => void = () => {}) {
  return render(dialog(true, onOpenChange))
}

describe("SearchCommandDialog focus", () => {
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
    workspace.conversations = [
      conversationRow(1, { agent_type: "claude_code" }),
      conversationRow(2, { agent_type: "codex" }),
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
    const ignore = () => {}
    const { rerender } = render(dialog(false, ignore))
    expect(fileTree.reset).toHaveBeenLastCalledWith(true)
    rerender(dialog(true, ignore))
    fileTree.reset.mockClear()
    rerender(dialog(false, ignore))
    expect(fileTree.reset).toHaveBeenCalledExactlyOnceWith(true)
  })
})

describe("SearchCommandDialog conversations", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: new Date("2026-12-04T10:00:00Z") })
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  const input = () => screen.getByRole<HTMLInputElement>("combobox")
  const rows = () => screen.queryAllByRole("option")
  const button = (name: string) => screen.getByRole("button", { name })
  const searches = () =>
    server.asked("conversation_search").map(({ query }) => query)

  /** The search answers `words` with these, and anything else with nothing. */
  function answer(
    found: Record<string, ConversationSearchHit[]>,
    more = false,
    status: ConversationSearchStatus = INDEXED
  ) {
    server.call.mockImplementation(
      async (command: string, args: { query: { query: string } }) =>
        command === "conversation_search"
          ? { hits: found[args.query.query] ?? [], more, status }
          : []
    )
  }

  async function settle(ms = 300) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms)
    })
  }

  async function type(value: string) {
    fireEvent.change(input(), { target: { value } })
    await settle()
  }

  it("searches every folder, and only the current one when told to", async () => {
    workspace.activeFolder = CODEG
    answer({ loader: [titleHit(1, { folder_id: 2 })] })
    renderDialog()
    expect(button(listText.allFolders)).toHaveAttribute("aria-pressed", "true")

    await type("loader")
    expect(rows()).toHaveLength(1)
    expect(rows()[0]).toHaveTextContent("relay")

    fireEvent.click(button("codeg"))
    await settle()
    fireEvent.click(button(listText.allFolders))
    await settle()
    expect(searches()).toEqual([
      { query: "loader", folder_ids: null, agent_types: null },
      { query: "loader", folder_ids: [1], agent_types: null },
      { query: "loader", folder_ids: null, agent_types: null },
    ])
  })

  it.each([
    ["no folder is open", null],
    [
      "the open one is a chat's own",
      { ...CODEG, id: 9, name: "c-9", kind: "chat" },
    ],
  ])("offers no other scope when %s", async (_when, activeFolder) => {
    workspace.activeFolder = activeFolder
    renderDialog()
    expect(
      screen.queryByRole("button", { name: listText.allFolders })
    ).toBeNull()
    await type("loader")
    expect(searches()).toMatchObject([{ folder_ids: null }])
  })

  it("offers the agents of the scope, and filters by no other", async () => {
    workspace.activeFolder = CODEG
    workspace.conversations = [
      conversationRow(1, { agent_type: "claude_code" }),
      conversationRow(2, { agent_type: "codex" }),
      conversationRow(3, { agent_type: "gemini", folder_id: 2 }),
    ]
    renderDialog()
    await type("loader")
    fireEvent.click(button("Gemini CLI"))
    await settle()
    expect(searches().slice(-1)[0]).toMatchObject({ agent_types: ["gemini"] })

    fireEvent.click(button("codeg"))
    await settle()
    expect(screen.queryByRole("button", { name: "Gemini CLI" })).toBeNull()
    expect(button(text.allAgents)).toHaveAttribute("aria-pressed", "true")
    expect(searches().slice(-1)[0]).toMatchObject({
      folder_ids: [1],
      agent_types: null,
    })
  })

  it("asks for words, and without them lists what an agent has", async () => {
    workspace.conversations = [
      conversationRow(1, { agent_type: "claude_code" }),
      conversationRow(2, { agent_type: "codex" }),
    ]
    server.call.mockImplementation(
      async (command: string): Promise<DbConversationSummary[]> =>
        command === "list_all_conversations"
          ? [conversationRow(2, { title: "Relay notes" })]
          : []
    )
    renderDialog()
    await settle()
    expect(screen.getByText(text.typeToSearch)).toBeInTheDocument()
    expect(server.call).not.toHaveBeenCalled()

    fireEvent.click(button("Codex"))
    await settle()
    expect(server.asked("list_all_conversations")).toMatchObject([
      { folderIds: null, search: null, agentType: "codex" },
    ])
    expect(rows()[0]).toHaveTextContent("Relay notes")
  })

  // cmdk would drop it: the words aren't in the row's value.
  it("lists a conversation that has the words only in a message", async () => {
    answer({ loader: [messageHit(1, {}, { title: "Something else" })] })
    renderDialog()
    await type("loader")
    expect(rows()).toHaveLength(1)
    expect(rows()[0]).toHaveTextContent("Something else")
    expect(rows()[0]).toHaveTextContent("…the loader of 1…")
  })

  it("opens the first conversation of a new list on Enter", async () => {
    const onOpenChange = vi.fn()
    answer({
      load: [titleHit(1), titleHit(2), titleHit(3)],
      loader: [titleHit(4), titleHit(1)],
    })
    renderDialog(onOpenChange)
    await type("load")
    fireEvent.keyDown(input(), { key: "ArrowDown" })
    expect(rows()[1]).toHaveAttribute("aria-selected", "true")

    await type("loader")
    expect(rows()[0]).toHaveAttribute("aria-selected", "true")
    fireEvent.keyDown(input(), { key: "Enter" })
    expect(openHit).toHaveBeenCalledExactlyOnceWith(titleHit(4))
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("doesn't open one found for the words before on Enter", async () => {
    answer({ load: [titleHit(1)], loader: [titleHit(4)] })
    renderDialog()
    await type("load")
    fireEvent.change(input(), { target: { value: "loader" } })
    fireEvent.keyDown(input(), { key: "Enter" })
    expect(openHit).not.toHaveBeenCalled()
    await settle()
    fireEvent.keyDown(input(), { key: "Enter" })
    expect(openHit).toHaveBeenCalledExactlyOnceWith(titleHit(4))
  })

  it("doesn't search in the middle of an IME composition", async () => {
    answer({ "loader 搜索": [titleHit(1)] })
    renderDialog()
    fireEvent.change(input(), { target: { value: "loader " } })
    // Typed just before it, and still to be searched for.
    fireEvent.compositionStart(input())
    fireEvent.change(input(), { target: { value: "loader sou" } })
    await settle(1000)
    fireEvent.change(input(), { target: { value: "loader sousuo" } })
    await settle(1000)
    expect(searches()).toEqual([])
    expect(input()).toHaveValue("loader sousuo")

    fireEvent.change(input(), { target: { value: "loader 搜索" } })
    fireEvent.compositionEnd(input())
    await settle()
    expect(searches()).toMatchObject([{ query: "loader 搜索" }])
    expect(rows()).toHaveLength(1)
  })

  it("tells a failed search from one that found nothing", async () => {
    server.call.mockRejectedValue(new TypeError("Failed to fetch"))
    renderDialog()
    await type("loader")
    expect(screen.getByText(listText.failed)).toBeInTheDocument()

    answer({})
    await type("loaders")
    expect(screen.getByText(text.noResults)).toBeInTheDocument()
    expect(screen.queryByText(listText.failed)).toBeNull()
  })

  it("says so while the index is being built", async () => {
    answer({ loader: [titleHit(1)] }, false, BUILDING)
    renderDialog()
    await type("loader")
    expect(screen.getByText(/320 \/ 900/)).toBeInTheDocument()

    act(() =>
      server.emit(CONVERSATION_SEARCH_STATUS_EVENT, { ...BUILDING, done: 400 })
    )
    expect(screen.getByText(/400 \/ 900/)).toBeInTheDocument()

    // Built, it is searched once more for what was missing.
    answer({ loader: [titleHit(1), titleHit(2)] })
    act(() => server.emit(CONVERSATION_SEARCH_STATUS_EVENT, INDEXED))
    expect(screen.queryByText(/ \/ 900/)).toBeNull()
    await settle()
    expect(rows()).toHaveLength(2)
  })

  it("says when only titles were searched, and when there is more", async () => {
    answer({ loader: [titleHit(1)] }, true, {
      enabled: false,
      building: false,
      done: 0,
      total: 0,
    })
    renderDialog()
    await type("loader")
    expect(screen.getByText(listText.titlesOnly)).toBeInTheDocument()
    expect(screen.getByText(listText.more)).toBeInTheDocument()

    // Neither is about files.
    fireEvent.click(button(text.tabFiles))
    expect(screen.queryByText(listText.titlesOnly)).toBeNull()
    expect(screen.queryByText(listText.more)).toBeNull()
  })

  it("searches titles with a server that has no more", async () => {
    server.call.mockImplementation(async (command: string) => {
      if (command === "list_all_conversations") {
        return [conversationRow(1, { title: "Loader fails" })]
      }
      throw { code: "not_implemented", message: "not available in web mode" }
    })
    renderDialog()
    await type("loader")
    expect(rows()[0]).toHaveTextContent("Loader fails")
    await type("loader f")
    expect(searches()).toHaveLength(1)
    expect(screen.queryByText(listText.titlesOnly)).toBeNull()
  })

  it("starts over the next time it opens", async () => {
    workspace.activeFolder = CODEG
    answer({ loader: [titleHit(1)] })
    const ignore = () => {}
    const { rerender } = renderDialog(ignore)
    fireEvent.click(button("codeg"))
    await type("loader")
    rerender(dialog(false, ignore))
    await settle(1000)
    rerender(dialog(true, ignore))
    expect(input()).toHaveValue("")
    expect(rows()).toHaveLength(0)
    expect(button(listText.allFolders)).toHaveAttribute("aria-pressed", "true")
  })
})

describe("SearchCommandDialog files", () => {
  it("looks in the current folder for what is in the box, as before", async () => {
    workspace.activeFolder = CODEG
    fileTree.files = ["loader.ts", "index.ts"].map((name) => ({
      name,
      lowerName: name,
      relativePath: `src/${name}`,
      lowerPath: `src/${name}`,
      kind: "file",
    }))
    renderDialog()
    fireEvent.click(screen.getByRole("button", { name: text.tabFiles }))
    // The heading, and the dialog's own name.
    expect(
      screen.getAllByText(
        text.dialogTitleWithFolder.replace("{name}", CODEG.name)
      )
    ).toHaveLength(2)
    expect(
      screen.queryByRole("button", { name: listText.allFolders })
    ).toBeNull()

    const box = screen.getByRole("combobox")
    fireEvent.compositionStart(box)
    fireEvent.change(box, { target: { value: "loader" } })
    expect(fileTree.asked).toHaveBeenLastCalledWith({
      folderPath: "/repo/codeg",
      enabled: true,
      query: "loader",
    })
    const files = screen.getAllByRole("option")
    expect(files).toHaveLength(1)
    expect(files[0]).toHaveTextContent("loader.ts")
    expect(server.asked("conversation_search")).toEqual([])
  })
})
