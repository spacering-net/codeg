import {
  act,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import {
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
// The chat's Markdown link pulls in the whole composer; the panels here
// have no links.
vi.mock("@/components/ai-elements/markdown-link", () => ({
  MarkdownLink: ({ children }: { children?: ReactNode }) => (
    <span>{children}</span>
  ),
}))

import { ExtensionPanel } from "@/components/extensions/declarative-panel"
import { useExtensionPanelContext } from "@/components/extensions/panel-context"
import fragment from "@/i18n/extensions/U5.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  PanelContext,
  PanelSpec,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { resetExtensionsStore } from "@/stores/extensions-store"
import {
  resetTabStore,
  useTabStore,
  type TabItemInternal,
} from "@/stores/tab-store"

/** Folders 3 and 4 are projects; 7 is a hidden chat folder. */
const FOLDERS = [
  { id: 3, name: "codeg", path: "/work/codeg", kind: "regular" },
  { id: 4, name: "site", path: "/work/site", kind: "regular" },
  { id: 7, name: "Chat", path: "/chats/7", kind: "chat" },
]

function tab(
  id: string,
  folderId: number,
  conversationId: number | null,
  extra: Partial<TabItemInternal> = {}
): TabItemInternal {
  return {
    id,
    kind: "conversation",
    folderId,
    conversationId,
    agentType: "claude_code",
    title: id,
    isPinned: false,
    ...extra,
  } as TabItemInternal
}

const TABS = [
  tab("a", 3, 42),
  tab("b", 4, 43),
  tab("chat1", 7, 50),
  tab("chat2", 7, 51),
  // A chat draft: no folder yet, marked as chat.
  tab("draft", 0, null, { isChat: true }),
]

function activate(tabId: string) {
  // The tab store alone, as a switch does it: the app-workspace store's
  // `activeFolderId` follows a commit later (`syncActiveFolderId`).
  act(() => {
    useTabStore.setState({ activeTabId: tabId })
  })
}

function syncFolder() {
  act(() => {
    useTabStore.getState().syncActiveFolderId()
  })
}

beforeEach(() => {
  useAppWorkspaceStore.setState({ allFolders: FOLDERS } as never)
  useTabStore.setState({ rawTabs: TABS, tabs: TABS, activeTabId: "a" })
  useTabStore.getState().syncActiveFolderId()
})

afterEach(() => {
  resetTabStore()
  resetAppWorkspaceStore()
  resetExtensionsStore()
})

describe("useExtensionPanelContext", () => {
  it("gives the active tab's folder and conversation, no folder in chat mode", () => {
    const { result } = renderHook(() => useExtensionPanelContext())
    expect(result.current).toEqual({ folderId: "3", conversationId: "42" })

    activate("chat1")
    expect(result.current).toEqual({ folderId: null, conversationId: "50" })
    activate("chat2")
    expect(result.current).toEqual({ folderId: null, conversationId: "51" })
    activate("draft")
    expect(result.current).toEqual({ folderId: null, conversationId: null })
    // A chat draft that was sent: its chat folder may not be listed yet.
    act(() => {
      const bound = tab("draft", 8, 60, { isChat: true })
      useTabStore.setState({ rawTabs: [...TABS.slice(0, 4), bound] })
    })
    expect(result.current).toEqual({ folderId: null, conversationId: "60" })

    activate("b")
    expect(result.current).toEqual({ folderId: "4", conversationId: "43" })
  })

  it("gives no context while the active tab's folder is not known yet", () => {
    act(() => {
      useAppWorkspaceStore.setState({
        allFolders: [],
        foldersHydrated: false,
      } as never)
    })
    const { result } = renderHook(() => useExtensionPanelContext())
    expect(result.current).toBeNull()
    // A chat draft needs no folder details.
    activate("draft")
    expect(result.current).toEqual({ folderId: null, conversationId: null })
    // Once they are in, a folder missing from them is a workspace folder.
    act(() => {
      useAppWorkspaceStore.setState({ foldersHydrated: true } as never)
    })
    activate("a")
    expect(result.current).toEqual({ folderId: "3", conversationId: "42" })
  })

  it("switches folder and conversation together, never one before the other", () => {
    const seen: (PanelContext | null)[] = []
    renderHook(() => {
      const context = useExtensionPanelContext()
      if (seen[seen.length - 1] !== context) seen.push(context)
      return context
    })

    activate("b")
    syncFolder()
    activate("chat1")
    syncFolder()
    activate("a")
    syncFolder()

    expect(seen).toEqual([
      { folderId: "3", conversationId: "42" },
      { folderId: "4", conversationId: "43" },
      { folderId: null, conversationId: "50" },
      { folderId: "3", conversationId: "42" },
    ])
  })
})

describe("a declarative panel at the window's place", () => {
  const messages = { extensions: { U5: fragment.en } }
  const extension = {
    instance: "acme.jira",
    activation: "a1",
    title: { en: "Jira" },
    panels: [],
  } as unknown as ExtensionContributions

  const spec: PanelSpec = {
    root: "main",
    elements: {
      main: {
        type: "Stack",
        props: {},
        children: ["conversation"],
        watch: {
          "/codeg/context": {
            action: "codeg.request",
            params: { name: "load", input: { $state: "/codeg/context" } },
          },
        },
      },
      conversation: {
        type: "Text",
        props: {
          text: { $template: "conversation ${/codeg/context/conversationId}" },
        },
      },
    },
  }

  const view: PanelView = {
    key: "ext:acme.jira:issue",
    panel: {
      id: "issue",
      title: { en: "Issue" },
      placements: ["workspace"],
      ui: "declarative",
    },
    spec,
  }

  function WindowPanel({ shownView = view }: { shownView?: PanelView }) {
    const context = useExtensionPanelContext()
    return (
      <NextIntlClientProvider locale="en" messages={messages}>
        <ExtensionPanel
          view={shownView}
          extension={extension}
          placement="workspace"
          context={context}
        />
      </NextIntlClientProvider>
    )
  }

  let backend: MockTransport
  const loads = () =>
    backend.callsTo("extensions_panel_request").map((call) => call.args)

  async function settled() {
    await act(async () => {
      for (let i = 0; i < 10; i += 1) await Promise.resolve()
    })
  }

  beforeAll(async () => {
    await import("@/components/extensions/declarative-panel/renderer")
  }, 30_000)

  beforeEach(() => {
    backend = createMockTransport()
    backend.answer("extensions_panel_request", { kind: "ok", value: null })
  })

  it("runs the watch once per switch, with the new pair", async () => {
    render(<WindowPanel />)
    expect(await screen.findByText("conversation 42")).toBeInTheDocument()
    await waitFor(() => expect(loads()).toHaveLength(1))

    // Another folder and conversation: one run, with both.
    activate("b")
    syncFolder()
    expect(await screen.findByText("conversation 43")).toBeInTheDocument()
    await settled()
    expect(loads()).toHaveLength(2)
    const pair = { folderId: "4", conversationId: "43" }
    expect(loads()[1]).toMatchObject({ input: pair, context: pair })

    // Chat mode: no folder, the conversation followed.
    activate("chat1")
    syncFolder()
    expect(await screen.findByText("conversation 50")).toBeInTheDocument()
    activate("chat2")
    syncFolder()
    expect(await screen.findByText("conversation 51")).toBeInTheDocument()
    await settled()
    expect(loads().slice(2)).toMatchObject([
      {
        input: { folderId: null, conversationId: "50" },
        context: { folderId: null, conversationId: "50" },
      },
      {
        input: { folderId: null, conversationId: "51" },
        context: { folderId: null, conversationId: "51" },
      },
    ])
  })

  it("waits for the folder details of a restored chat, then loads once without a folder", async () => {
    // Tabs restored, folder details not in yet.
    act(() => {
      useAppWorkspaceStore.setState({
        allFolders: [],
        foldersHydrated: false,
      } as never)
      useTabStore.setState({ activeTabId: "chat1" })
    })
    render(<WindowPanel />)
    await settled()
    expect(loads()).toHaveLength(0)

    act(() => {
      useAppWorkspaceStore.setState({
        allFolders: FOLDERS,
        foldersHydrated: true,
      } as never)
    })
    expect(await screen.findByText("conversation 50")).toBeInTheDocument()
    await settled()
    expect(loads()).toEqual([
      expect.objectContaining({
        input: { folderId: null, conversationId: "50" },
        context: { folderId: null, conversationId: "50" },
      }),
    ])
  })

  it("waits for the folder details of a restored project, then loads once with it", async () => {
    act(() => {
      useAppWorkspaceStore.setState({
        allFolders: [],
        foldersHydrated: false,
      } as never)
    })
    render(<WindowPanel />)
    await settled()
    expect(loads()).toHaveLength(0)

    act(() => {
      useAppWorkspaceStore.setState({
        allFolders: FOLDERS,
        foldersHydrated: true,
      } as never)
    })
    expect(await screen.findByText("conversation 42")).toBeInTheDocument()
    await settled()
    expect(loads()).toEqual([
      expect.objectContaining({
        input: { folderId: "3", conversationId: "42" },
      }),
    ])
  })

  describe("while the new place is not known yet", () => {
    /** The watch, a button that acts with the context, and one whose
     *  answer is written to `/result`. */
    const actingView: PanelView = {
      ...view,
      spec: {
        ...spec,
        elements: {
          ...spec.elements,
          main: {
            ...(spec.elements.main as object),
            children: [
              "conversation",
              "act",
              "slow",
              "result",
              "asked",
              "save",
            ],
          },
          act: {
            type: "Button",
            props: { label: "Act" },
            on: {
              press: {
                action: "codeg.request",
                params: { name: "act", input: { $state: "/codeg/context" } },
              },
            },
          },
          slow: {
            type: "Button",
            props: { label: "Slow" },
            on: {
              press: {
                action: "codeg.request",
                params: { name: "slow", resultPath: "/result" },
              },
            },
          },
          result: {
            type: "Text",
            props: { text: { $template: "result ${/result}" } },
          },
          asked: {
            type: "Button",
            props: { label: "Act after asking" },
            on: {
              press: {
                action: "codeg.request",
                params: { name: "act", input: { $state: "/codeg/context" } },
                confirm: { title: "Act here?", message: "It acts here." },
              },
            },
          },
          // Saves, then asks before publishing; a failure rolls back.
          save: {
            type: "Button",
            props: { label: "Save" },
            on: {
              press: {
                action: "codeg.request",
                params: { name: "save" },
                onSuccess: {
                  action: "codeg.request",
                  params: {
                    name: "publish",
                    input: { $state: "/codeg/context" },
                  },
                  confirm: { title: "Publish?", message: "It publishes." },
                },
                onError: {
                  action: "codeg.request",
                  params: {
                    name: "rollback",
                    input: { $state: "/codeg/context" },
                  },
                },
              },
            },
          },
        },
      },
    }

    /** Tab "c" is in folder 9, whose details are not in yet. */
    function addUnresolvedTab() {
      const tabs = [...TABS, tab("c", 9, 60)]
      useTabStore.setState({ rawTabs: tabs, tabs })
    }

    function resolveFolder9() {
      act(() => {
        useAppWorkspaceStore.setState({
          allFolders: [
            ...FOLDERS,
            { id: 9, name: "docs", path: "/work/docs", kind: "regular" },
          ],
        } as never)
      })
    }

    it("acts on nothing, drops the previous tab's answer, then loads once", async () => {
      addUnresolvedTab()
      render(<WindowPanel shownView={actingView} />)
      expect(await screen.findByText("conversation 42")).toBeInTheDocument()
      await waitFor(() => expect(loads()).toHaveLength(1))

      const slow = backend.defer("extensions_panel_request")
      fireEvent.click(screen.getByRole("button", { name: "Slow" }))
      await waitFor(() => expect(slow.called).toBe(true))

      activate("c")
      // Pressed now, it would act on conversation 42: refused.
      fireEvent.click(screen.getByRole("button", { name: "Act" }))
      await settled()
      expect(loads()).toHaveLength(2)

      // The answer asked for 42 comes back: dropped.
      slow.resolve({ kind: "ok", value: "for 42" })
      await settled()
      expect(screen.queryByText("result for 42")).toBeNull()

      // The place settles: one load, with it.
      resolveFolder9()
      expect(await screen.findByText("conversation 60")).toBeInTheDocument()
      await settled()
      expect(loads()).toHaveLength(3)
      const pair = { folderId: "9", conversationId: "60" }
      expect(loads()[2]).toMatchObject({
        name: "load",
        input: pair,
        context: pair,
      })
    })

    it("drops a chat draft's answer: not knowing is not the empty place", async () => {
      addUnresolvedTab()
      activate("draft")
      render(<WindowPanel shownView={actingView} />)
      await waitFor(() => expect(loads()).toHaveLength(1))
      expect(loads()[0]).toMatchObject({
        context: { folderId: null, conversationId: null },
      })

      const slow = backend.defer("extensions_panel_request")
      fireEvent.click(await screen.findByRole("button", { name: "Slow" }))
      await waitFor(() => expect(slow.called).toBe(true))

      activate("c")
      slow.resolve({ kind: "ok", value: "for the draft" })
      await settled()
      expect(screen.queryByText("result for the draft")).toBeNull()

      resolveFolder9()
      await settled()
      expect(loads()).toHaveLength(3)
      expect(loads()[2]).toMatchObject({
        name: "load",
        context: { folderId: "9", conversationId: "60" },
      })
    })

    const acts = () => loads().filter((args) => args.name === "act")

    /** Press the confirmed button; the dialog asks. */
    async function pressAsked() {
      fireEvent.click(
        await screen.findByRole("button", { name: "Act after asking" })
      )
      expect(await screen.findByRole("alertdialog")).toBeInTheDocument()
    }

    it("cancels a confirmation asked before the place settled", async () => {
      addUnresolvedTab()
      render(<WindowPanel shownView={actingView} />)
      await waitFor(() => expect(loads()).toHaveLength(1))

      activate("c")
      // Asked while the panel still shows conversation 42.
      await pressAsked()
      resolveFolder9()
      await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
      await settled()
      expect(acts()).toEqual([])

      // Asked again: the settled place.
      await pressAsked()
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }))
      await waitFor(() => expect(acts()).toHaveLength(1))
      const pair = { folderId: "9", conversationId: "60" }
      expect(acts()[0]).toMatchObject({ input: pair, context: pair })
    })

    it("cancels a confirmation when the window moves to another place", async () => {
      render(<WindowPanel shownView={actingView} />)
      await waitFor(() => expect(loads()).toHaveLength(1))

      await pressAsked()
      activate("b")
      syncFolder()
      await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
      await settled()
      expect(acts()).toEqual([])

      await pressAsked()
      fireEvent.click(screen.getByRole("button", { name: "Confirm" }))
      await waitFor(() => expect(acts()).toHaveLength(1))
      const pair = { folderId: "4", conversationId: "43" }
      expect(acts()[0]).toMatchObject({ input: pair, context: pair })
    })

    const named = (name: string) => loads().filter((args) => args.name === name)

    /** Save, which asks before its follow-up. */
    async function saveAndAsk() {
      fireEvent.click(await screen.findByRole("button", { name: "Save" }))
      expect(await screen.findByRole("alertdialog")).toBeInTheDocument()
      expect(named("save")).toHaveLength(1)
    }

    it("puts away a follow-up's confirmation on a switch: nothing follows", async () => {
      render(<WindowPanel shownView={actingView} />)
      await waitFor(() => expect(loads()).toHaveLength(1))

      await saveAndAsk()
      activate("b")
      syncFolder()
      await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
      await settled()
      expect(named("publish")).toEqual([])
      expect(named("rollback")).toEqual([])
    })

    it("runs the error follow-up when the user cancels", async () => {
      render(<WindowPanel shownView={actingView} />)
      await waitFor(() => expect(loads()).toHaveLength(1))

      await saveAndAsk()
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }))
      await waitFor(() => expect(named("rollback")).toHaveLength(1))
      const pair = { folderId: "3", conversationId: "42" }
      expect(named("rollback")[0]).toMatchObject({ input: pair, context: pair })
      expect(named("publish")).toEqual([])
    })
  })
})
