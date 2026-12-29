import { act, fireEvent, render, renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({
  openTab: vi.fn(),
  setRoute: vi.fn(),
  openConversations: vi.fn(),
  toastError: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/contexts/aux-panel-context", () => ({
  useOptionalAuxPanelContext: () => ({ openTab: h.openTab }),
  useOptionalAuxPanelTabs: () => ({ openTab: h.openTab }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => ({
    routeId: "conversations",
    isConversations: true,
    setRoute: h.setRoute,
    openConversations: h.openConversations,
  }),
}))

import b1 from "@/i18n/extensions/B1.json"
import u3 from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  MountDeclarations,
  SlashCommandContribution,
  SlashCommandResult,
} from "@/lib/extensions/types.gen"
import type { FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionSlashCommandRows,
  slashMenuEntryAt,
  useExtensionSlashCommandRows,
  useOpenExtensionPanel,
} from "./slash-commands"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

type WithMounts = ExtensionContributions & {
  mounts?: MountDeclarations | null
}

function command(
  id: string,
  title: string,
  over: Partial<SlashCommandContribution> = {}
): SlashCommandContribution {
  return { id, name: id, title: { en: title }, ...over }
}

function extension(
  instance: string,
  title: string,
  slashCommands: SlashCommandContribution[],
  activation = "a1"
): WithMounts {
  return {
    instance,
    activation,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [
      {
        key: `ext:${instance}:board`,
        panel: {
          id: "board",
          title: { en: "Board" },
          placements: ["workspace"],
          ui: "declarative",
        },
      },
    ],
    statusBar: [],
    navBadges: [],
    mounts: { slashCommands },
  }
}

const jira = extension("acme.jira", "Jira", [
  command("issue", "Insert issue", {
    description: { en: "Insert an issue key" },
  }),
  command("sprint", "Sprint summary"),
])
const guard = extension("acme.guard", "Guard", [command("lint", "Check lint")])

function show(list: WithMounts[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B1: b1.en, U3: u3.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

function rowKeys(container: HTMLElement): string[] {
  return [...container.querySelectorAll("[data-extension-slash-command]")].map(
    (row) => row.getAttribute("data-extension-slash-command") ?? ""
  )
}

/** Lets the mock transport's promise chain settle. */
async function settle() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve()
  })
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  h.openTab.mockReset()
  h.setRoute.mockReset()
  h.openConversations.mockReset()
  h.toastError.mockReset()
})

afterEach(() => {
  resetExtensionsStore()
  useAppWorkspaceStore.setState({ allFolders: [] })
})

describe("ExtensionSlashCommandRows", () => {
  it("lists the matching commands of every active extension, by name and title", () => {
    show([jira, guard])
    const { container, rerender } = render(
      <Intl>
        <ExtensionSlashCommandRows
          filter=""
          conversationId={null}
          folderPath={null}
        />
      </Intl>
    )
    expect(rowKeys(container)).toEqual([
      "acme.jira/issue",
      "acme.jira/sprint",
      "acme.guard/lint",
    ])
    const first = container.querySelector(
      '[data-extension-slash-command="acme.jira/issue"]'
    )
    expect(first).toHaveTextContent("/issue")
    expect(first).toHaveTextContent("Insert issue")
    expect(first).toHaveTextContent("Jira")
    expect(first?.hasAttribute("data-slash-row")).toBe(true)
    expect(decorPartOf(first!, "menuItem")).toBe(first)

    // By name.
    rerender(
      <Intl>
        <ExtensionSlashCommandRows
          filter="iss"
          conversationId={null}
          folderPath={null}
        />
      </Intl>
    )
    expect(rowKeys(container)).toEqual(["acme.jira/issue"])

    // By the title in the current language.
    rerender(
      <Intl>
        <ExtensionSlashCommandRows
          filter="summary"
          conversationId={null}
          folderPath={null}
        />
      </Intl>
    )
    expect(rowKeys(container)).toEqual(["acme.jira/sprint"])
    expect(backend.calls).toEqual([])
  })

  it("offers a `workspace` command only with a folder and a `conversation` command only in an existing conversation", () => {
    show([
      extension("acme.scoped", "Scoped", [
        command("anywhere", "Anywhere"),
        command("here", "Workspace", { scope: "workspace" }),
        command("this", "Conversation", { scope: "conversation" }),
      ]),
    ])
    const view = (conversationId: number | null, folderPath: string | null) => (
      <Intl>
        <ExtensionSlashCommandRows
          filter=""
          conversationId={conversationId}
          folderPath={folderPath}
        />
      </Intl>
    )
    const { container, rerender } = render(view(null, null))
    expect(rowKeys(container)).toEqual(["acme.scoped/anywhere"])

    rerender(view(null, "/repo"))
    expect(rowKeys(container)).toEqual([
      "acme.scoped/anywhere",
      "acme.scoped/here",
    ])

    // A draft (negative id) is not an existing conversation.
    rerender(view(-3, "/repo"))
    expect(rowKeys(container)).toEqual([
      "acme.scoped/anywhere",
      "acme.scoped/here",
    ])

    rerender(view(12, "/repo"))
    expect(rowKeys(container)).toEqual([
      "acme.scoped/anywhere",
      "acme.scoped/here",
      "acme.scoped/this",
    ])
  })

  it("applies insertText, replaceDraft and clear to the draft and sends nothing", async () => {
    show([jira])
    const onResult = vi.fn<(result: SlashCommandResult) => void>()
    const answers: SlashCommandResult[] = [
      { kind: "insertText", text: "ACME-42" },
      { kind: "replaceDraft", text: "line one\nline two" },
      { kind: "clear" },
    ]
    for (const value of answers) {
      backend.answerOnce("extensions_contrib_request", { kind: "ok", value })
    }
    const { container } = render(
      <Intl>
        <ExtensionSlashCommandRows
          filter="iss"
          conversationId={12}
          folderPath={null}
          draft="Fix /iss"
          onResult={onResult}
        />
      </Intl>
    )
    const row = container.querySelector(
      '[data-extension-slash-command="acme.jira/issue"]'
    ) as HTMLElement
    for (let i = 0; i < answers.length; i += 1) {
      fireEvent.mouseDown(row)
      await settle()
    }
    expect(onResult.mock.calls.map(([result]) => result)).toEqual(answers)

    // Only the extension was asked: no prompt, no command.
    expect(backend.commands()).toEqual([
      "extensions_contrib_request",
      "extensions_contrib_request",
      "extensions_contrib_request",
    ])
    expect(backend.lastCall("extensions_contrib_request")?.args).toEqual({
      instance: "acme.jira",
      kind: "slashCommand",
      id: "issue",
      input: { args: "", draft: "Fix /iss", conversationId: "12" },
    })
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("runs the command or opens the panel a result names", async () => {
    show([jira])
    // A folder workspace: a `workspace` panel may open as an aux tab.
    useAppWorkspaceStore.setState({
      allFolders: [{ id: 7, path: "/repo" } as FolderDetail],
    })
    const onResult = vi.fn()
    backend.answer("extensions_command_invoke", { kind: "ok", value: null })
    backend
      .answerOnce("extensions_contrib_request", {
        kind: "ok",
        value: { kind: "runCommand", command: "sync", args: { full: true } },
      })
      .answerOnce("extensions_contrib_request", {
        kind: "ok",
        value: { kind: "openPanel", panel: "board" },
      })
      .answerOnce("extensions_contrib_request", {
        kind: "ok",
        value: { kind: "openPanel", panel: "missing" },
      })
      .answerOnce("extensions_contrib_request", {
        kind: "error",
        error: { code: -32603, message: "Jira is down" },
      })
    const { container } = render(
      <Intl>
        <ExtensionSlashCommandRows
          filter=""
          conversationId={null}
          folderPath="/repo"
          onResult={onResult}
        />
      </Intl>
    )
    const row = container.querySelector(
      '[data-extension-slash-command="acme.jira/sprint"]'
    ) as HTMLElement

    fireEvent.mouseDown(row)
    await settle()
    expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
      instance: "acme.jira",
      command: "sync",
      args: { full: true },
    })

    fireEvent.mouseDown(row)
    await settle()
    expect(h.openConversations).toHaveBeenCalledTimes(1)
    expect(h.openTab).toHaveBeenCalledWith("ext:acme.jira:board")

    // A panel the extension does not contribute opens nothing.
    fireEvent.mouseDown(row)
    await settle()
    expect(h.openTab).toHaveBeenCalledTimes(1)
    expect(h.toastError).toHaveBeenCalledWith(
      "The panel of Jira is not available"
    )

    // The extension's error is shown; the draft is left alone.
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    fireEvent.mouseDown(row)
    await settle()
    expect(h.toastError).toHaveBeenLastCalledWith(
      "Jira could not run /sprint",
      { description: "Jira is down" }
    )
    error.mockRestore()
    expect(onResult).not.toHaveBeenCalled()
  })

  it("drops a result that comes back after the input moved to another conversation", async () => {
    show([jira])
    const onResult = vi.fn()
    const view = (conversationId: number) => (
      <Intl>
        <ExtensionSlashCommandRows
          filter="iss"
          conversationId={conversationId}
          folderPath={null}
          onResult={onResult}
        />
      </Intl>
    )
    const { container, rerender } = render(view(7))
    const row = () =>
      container.querySelector(
        '[data-extension-slash-command="acme.jira/issue"]'
      ) as HTMLElement

    // Moved to another conversation before the answer.
    const late = backend.defer("extensions_contrib_request")
    fireEvent.mouseDown(row())
    rerender(view(8))
    late.resolve({ kind: "ok", value: { kind: "insertText", text: "late" } })
    await settle()
    expect(onResult).not.toHaveBeenCalled()

    // The extension was reactivated before the answer.
    const stale = backend.defer("extensions_contrib_request")
    fireEvent.mouseDown(row())
    act(() =>
      show([
        extension(
          "acme.jira",
          "Jira",
          [command("issue", "Insert issue")],
          "a2"
        ),
      ])
    )
    stale.resolve({ kind: "ok", value: { kind: "insertText", text: "old" } })
    await settle()
    expect(onResult).not.toHaveBeenCalled()

    // An answer for where the input still is applies.
    backend.answerOnce("extensions_contrib_request", {
      kind: "ok",
      value: { kind: "insertText", text: "now" },
    })
    fireEvent.mouseDown(row())
    await settle()
    expect(onResult).toHaveBeenCalledWith({ kind: "insertText", text: "now" })
  })

  it("hands a failed command back to the input so it can restore the text", async () => {
    show([jira])
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    const onResult = vi.fn<(result: SlashCommandResult) => void>()
    const onError = vi.fn<() => void>()
    const { result, rerender } = renderHook(
      ({ conversationId }: { conversationId: number }) =>
        useExtensionSlashCommandRows({
          filter: "iss",
          conversationId,
          folderPath: null,
        }),
      { wrapper: Intl, initialProps: { conversationId: 12 } }
    )
    const row = () => result.current.rows[0]
    const request = { args: "PROJ-1", draft: "/iss PROJ-1", onResult, onError }

    // An error answer: the toast, then the request's `onError`.
    backend.answerOnce("extensions_contrib_request", {
      kind: "error",
      error: { code: -32603, message: "Jira is down" },
    })
    act(() => result.current.choose(row(), request))
    await settle()
    expect(h.toastError).toHaveBeenLastCalledWith("Jira could not run /issue", {
      description: "Jira is down",
    })
    expect(onError).toHaveBeenCalledTimes(1)

    // The transport failing counts the same.
    backend.failOnce("extensions_contrib_request", "connection lost")
    act(() => result.current.choose(row(), request))
    await settle()
    expect(onError).toHaveBeenCalledTimes(2)

    // A result that came back is applied, not restored over.
    backend.answerOnce("extensions_contrib_request", {
      kind: "ok",
      value: { kind: "clear" },
    })
    act(() => result.current.choose(row(), request))
    await settle()
    expect(onResult).toHaveBeenCalledWith({ kind: "clear" })
    expect(onError).toHaveBeenCalledTimes(2)

    // A failure after the input moved elsewhere is dropped: nothing goes
    // back into another conversation's draft.
    const late = backend.defer("extensions_contrib_request")
    act(() => result.current.choose(row(), request))
    rerender({ conversationId: 13 })
    late.resolve({
      kind: "error",
      error: { code: -32603, message: "late" },
    })
    await settle()
    expect(onError).toHaveBeenCalledTimes(2)
    error.mockRestore()
  })

  it("opens a panel through the one opener every mount point shares", () => {
    show([jira])
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 7, path: "/repo" } as FolderDetail,
        { id: 9, path: "/chat", kind: "chat" } as unknown as FolderDetail,
      ],
    })
    const { result } = renderHook(() => useOpenExtensionPanel(), {
      wrapper: Intl,
    })
    const order: string[] = []
    h.openTab.mockImplementation((tab: string) => order.push(`aux:${tab}`))
    h.openConversations.mockImplementation(() => order.push("conversations"))

    // A folder workspace: the conversation made current first, then the tab.
    let opened = false
    act(() => {
      opened = result.current("acme.jira", "board", {
        folderId: 7,
        openConversation: () => {
          order.push("open-conversation")
          return false
        },
      })
    })
    expect(opened).toBe(true)
    expect(order).toEqual([
      "open-conversation",
      "conversations",
      "aux:ext:acme.jira:board",
    ])

    // Making the conversation current switched tabs: the panel a task later.
    order.length = 0
    vi.useFakeTimers()
    try {
      act(() => {
        result.current("acme.jira", "board", {
          folderId: 7,
          openConversation: () => {
            order.push("switch")
            return true
          },
        })
      })
      expect(order).toEqual(["switch"])
      act(() => {
        vi.runAllTimers()
      })
      expect(order).toEqual([
        "switch",
        "conversations",
        "aux:ext:acme.jira:board",
      ])
    } finally {
      vi.useRealTimers()
    }

    // A chat-mode folder, no folder, or a panel not contributed now: a
    // workspace-only panel has nowhere to open.
    h.openTab.mockClear()
    expect(result.current("acme.jira", "board", { folderId: 9 })).toBe(false)
    expect(result.current("acme.jira", "board", { folderId: null })).toBe(false)
    expect(result.current("acme.jira", "gone", { folderId: 7 })).toBe(false)
    expect(h.openTab).not.toHaveBeenCalled()
  })

  it("renders nothing and asks nothing while extensions are off", () => {
    show([jira, guard], false)
    const { container } = render(
      <Intl>
        <ExtensionSlashCommandRows
          filter=""
          conversationId={12}
          folderPath="/repo"
        />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
    const { result } = renderHook(
      () =>
        useExtensionSlashCommandRows({
          filter: "",
          conversationId: 12,
          folderPath: "/repo",
        }),
      { wrapper: Intl }
    )
    expect(result.current.rows).toEqual([])
    expect(result.current.available).toBe(false)
    expect(backend.calls).toEqual([])
  })

  it("keyboard selection reaches the extension rows after the agent's commands", () => {
    show([jira, guard])
    const { result } = renderHook(
      () =>
        useExtensionSlashCommandRows({
          filter: "",
          conversationId: null,
          folderPath: null,
        }),
      { wrapper: Intl }
    )
    const rows = result.current.rows
    expect(rows.map((row) => row.key)).toEqual([
      "acme.jira/issue",
      "acme.jira/sprint",
      "acme.guard/lint",
    ])
    expect(result.current.available).toBe(true)

    // [2 agent commands, 1 disk skill, 3 extension rows]
    const counts = { commands: 2, skills: 1 }
    expect(slashMenuEntryAt(0, counts, rows)).toEqual({
      kind: "command",
      index: 0,
    })
    expect(slashMenuEntryAt(2, counts, rows)).toEqual({
      kind: "skill",
      index: 0,
    })
    expect(slashMenuEntryAt(3, counts, rows)).toEqual({
      kind: "extension",
      row: rows[0],
    })
    expect(slashMenuEntryAt(5, counts, rows)).toEqual({
      kind: "extension",
      row: rows[2],
    })
    expect(slashMenuEntryAt(6, counts, rows)).toBeNull()

    // The host's rows and its selection (index within these rows).
    const { container } = render(
      <Intl>
        <ExtensionSlashCommandRows
          filter=""
          conversationId={null}
          folderPath={null}
          rows={rows}
          selectedIndex={5 - counts.commands - counts.skills}
        />
      </Intl>
    )
    const rendered = container.querySelectorAll("[data-slash-row]")
    expect(rendered).toHaveLength(3)
    expect(rendered[2]).toHaveClass("bg-accent")
    expect(rendered[0]).not.toHaveClass("bg-accent")
  })
})
