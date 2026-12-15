import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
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

const mocks = vi.hoisted(() => ({
  throwInRenderer: false,
  toast: { error: vi.fn(), info: vi.fn(), success: vi.fn() },
  openInSystemBrowser: vi.fn(),
  openWithOsHandler: vi.fn(),
  copyTextToClipboard: vi.fn(),
  openTab: vi.fn(),
  openNewConversationTab: vi.fn(),
  addFolderToWorkspaceById: vi.fn(),
}))

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
vi.mock("sonner", async (importOriginal) => ({
  ...(await importOriginal<typeof import("sonner")>()),
  toast: mocks.toast,
}))
vi.mock("@/lib/link-open", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/link-open")>()),
  openInSystemBrowser: mocks.openInSystemBrowser,
  openWithOsHandler: mocks.openWithOsHandler,
}))
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextToClipboard: mocks.copyTextToClipboard,
}))
// The chat's Markdown link pulls in the whole composer; the panels here
// have no links.
vi.mock("@/components/ai-elements/markdown-link", () => ({
  MarkdownLink: ({ children }: { children?: ReactNode }) => (
    <span>{children}</span>
  ),
}))
vi.mock("@/stores/tab-store", () => ({
  useTabActions: () => ({
    openTab: mocks.openTab,
    openNewConversationTab: mocks.openNewConversationTab,
  }),
  // The shared openers (`../open-target`) load it on use.
  useTabStore: {
    getState: () => ({
      openTab: mocks.openTab,
      openNewConversationTab: mocks.openNewConversationTab,
    }),
  },
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: {
    getState: () => ({
      addFolderToWorkspaceById: mocks.addFolderToWorkspaceById,
    }),
  },
}))
// json-render's renderer, made to throw on demand: an error outside the
// library's own per-element boundaries is the panel boundary's to catch.
vi.mock("@json-render/react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@json-render/react")>()
  const Original = actual.Renderer
  return {
    ...actual,
    Renderer: (props: Parameters<typeof Original>[0]) => {
      if (mocks.throwInRenderer) throw new Error("the renderer blew up")
      return <Original {...props} />
    },
  }
})

import { ExtensionPanel } from "@/components/extensions/declarative-panel"
import { ExtensionPanelShownProvider } from "@/components/extensions/panel-context"
import {
  resetFrameLaunches,
  takeFrameLaunch,
} from "@/components/extensions/frame/launch"
import {
  createPanelStore,
  mergeProcessState,
} from "@/components/extensions/declarative-panel/panel-store"
import {
  useWorkbenchRoute,
  WorkbenchRouteProvider,
} from "@/contexts/workbench-route-context"
import fragment from "@/i18n/extensions/U5.json"
import {
  __resetComposerDraftForTests,
  subscribeComposerDraft,
  type ComposerDraftRequest,
} from "@/lib/extensions/composer-draft"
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
import { clearTasksFocus, peekTasksFocus } from "@/lib/workbench-focus"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

const m = fragment.en
const messages = { extensions: { U5: fragment.en } }

const PANEL_KEY = "ext:acme.jira:issue"
const context: PanelContext = { folderId: "3", conversationId: "42" }
const extension = {
  instance: "acme.jira",
  activation: "6f1c2d3e-4b5a-4c7d-8e9f-0a1b2c3d4e5f",
  revision: { kind: "installed", contentSha256: "9f2c".padEnd(64, "0") },
  version: "1.0.0",
  title: { en: "Jira" },
  media: {},
  themes: [],
  terminalThemes: [],
  quickMessages: [],
  automationTemplates: [],
  commands: [],
  panels: [],
  statusBar: [],
  navBadges: [],
} as unknown as ExtensionContributions

function panelView(
  spec: PanelSpec | null,
  state?: Record<string, unknown> | null
): PanelView {
  return {
    key: PANEL_KEY,
    panel: {
      id: "issue",
      title: { en: "Issue" },
      placements: ["workspace"],
      ui: "declarative",
    },
    spec,
    state,
  }
}

/** The issue card of the contract samples (`contrib-snapshot.json`), with
 *  a line of text showing what the actions wrote. */
const issueSpec: PanelSpec = {
  root: "card",
  elements: {
    card: {
      type: "Card",
      props: { title: "PROJ-123" },
      children: ["status", "result"],
    },
    status: { type: "Text", props: { text: { $state: "/status" } } },
    result: { type: "Text", props: { text: { $state: "/result" } } },
  },
  state: { status: "Open" },
}

/** One button per action, each under the given label. */
function buttonsSpec(
  buttons: { label: string; action: string; params: object }[]
): PanelSpec {
  const elements: Record<string, unknown> = {
    main: {
      type: "Stack",
      props: {},
      children: buttons.map((_, index) => `button${index}`),
    },
  }
  buttons.forEach(({ label, action, params }, index) => {
    elements[`button${index}`] = {
      type: "Button",
      props: { label },
      on: { press: { action, params } },
    }
  })
  return { root: "main", elements }
}

function RouteProbe() {
  return <output data-testid="route">{useWorkbenchRoute().routeId}</output>
}

function Panel({ view }: { view: PanelView }) {
  return (
    <NextIntlClientProvider locale="en" messages={messages}>
      <WorkbenchRouteProvider>
        <RouteProbe />
        <ExtensionPanel
          view={view}
          extension={extension}
          placement="workspace"
          context={context}
        />
      </WorkbenchRouteProvider>
    </NextIntlClientProvider>
  )
}

function renderPanel(view: PanelView) {
  const result = render(<Panel view={view} />)
  return {
    ...result,
    push: (next: PanelView) => result.rerender(<Panel view={next} />),
  }
}

function polluted(): unknown {
  return (Object.prototype as Record<string, unknown>).polluted
}

let backend: MockTransport

beforeAll(async () => {
  // The panel's body is loaded lazily; load it once up front so the first
  // test does not wait on the transform.
  await import("@/components/extensions/declarative-panel/renderer")
}, 30_000)

beforeEach(() => {
  backend = createMockTransport()
  mocks.throwInRenderer = false
  mocks.toast.error.mockReset()
  mocks.toast.info.mockReset()
  mocks.toast.success.mockReset()
  mocks.openInSystemBrowser.mockReset().mockResolvedValue(undefined)
  mocks.openWithOsHandler.mockReset().mockResolvedValue(undefined)
  mocks.copyTextToClipboard.mockReset().mockResolvedValue(true)
  mocks.openTab.mockReset()
  mocks.openNewConversationTab.mockReset()
  mocks.addFolderToWorkspaceById.mockReset()
  window.localStorage.clear()
})

afterEach(() => {
  __resetComposerDraftForTests()
  clearTasksFocus(peekTasksFocus())
  resetExtensionsStore()
  resetFrameLaunches()
  delete (Object.prototype as Record<string, unknown>).polluted
})

describe("json-render panel", () => {
  it("renders the panel spec with its state", async () => {
    renderPanel(panelView(issueSpec, { status: "In Progress" }))

    expect(await screen.findByText("PROJ-123")).toBeInTheDocument()
    // The process's state, not the spec's initial one.
    expect(screen.getByText("In Progress")).toBeInTheDocument()
    expect(screen.queryByText("Open")).not.toBeInTheDocument()
  })

  it("sends a panel action as panelRequest with the window context", async () => {
    backend.answer("extensions_panel_request", { kind: "ok", value: "Synced" })
    const spec: PanelSpec = {
      root: "card",
      elements: {
        card: {
          type: "Card",
          props: { title: "PROJ-123" },
          children: ["sync", "result"],
        },
        sync: {
          type: "Button",
          props: { label: "Sync" },
          on: {
            press: {
              action: "codeg.request",
              params: {
                name: "sync",
                input: { $state: "/status" },
                resultPath: "/result",
              },
            },
          },
        },
        result: { type: "Text", props: { text: { $state: "/result" } } },
      },
    }
    renderPanel(panelView(spec, { status: "Open" }))

    fireEvent.click(await screen.findByRole("button", { name: "Sync" }))

    expect(await screen.findByText("Synced")).toBeInTheDocument()
    expect(backend.callsTo("extensions_panel_request")).toHaveLength(1)
    expect(backend.lastCall("extensions_panel_request")?.args).toEqual({
      key: PANEL_KEY,
      name: "sync",
      input: "Open",
      context,
    })
  })

  it("drops a second press of an action that is still running", async () => {
    const held = backend.defer("extensions_panel_request")
    renderPanel(
      panelView(
        buttonsSpec([
          { label: "Sync", action: "codeg.request", params: { name: "sync" } },
        ])
      )
    )
    const button = await screen.findByRole("button", { name: "Sync" })

    fireEvent.click(button)
    fireEvent.click(button)
    await waitFor(() => expect(held.called).toBe(true))
    held.resolve({ kind: "ok", value: null })

    await waitFor(() =>
      expect(backend.callsTo("extensions_panel_request")).toHaveLength(1)
    )
  })

  it("shows a failed panel action as a toast and runs its onError", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    backend.answer("extensions_panel_request", {
      kind: "error",
      error: { code: -32000, message: "Jira is down" },
    })
    const spec: PanelSpec = {
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["sync", "result"] },
        sync: {
          type: "Button",
          props: { label: "Sync" },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "sync" },
              onSuccess: { set: { "/result": "Synced" } },
              onError: { set: { "/result": "$error.message" } },
            },
          },
        },
        result: { type: "Text", props: { text: { $state: "/result" } } },
      },
    }
    renderPanel(panelView(spec, {}))

    fireEvent.click(await screen.findByRole("button", { name: "Sync" }))

    expect(await screen.findByText("Jira is down")).toBeInTheDocument()
    expect(mocks.toast.error).toHaveBeenCalledWith(m.action.failed, {
      description: "Jira is down",
    })
    expect(screen.queryByText("Synced")).toBeNull()
    vi.mocked(console.error).mockRestore()
  })

  it("passes repeat item values to the host actions", async () => {
    const spec: PanelSpec = {
      root: "list",
      elements: {
        list: {
          type: "Stack",
          props: {},
          repeat: { statePath: "/issues" },
          children: ["copy"],
        },
        copy: {
          type: "Button",
          props: { label: { $item: "key" } },
          on: {
            press: { action: "codeg.copy", params: { text: { $item: "key" } } },
          },
        },
      },
    }
    renderPanel(
      panelView(spec, { issues: [{ key: "PROJ-1" }, { key: "PROJ-2" }] })
    )

    fireEvent.click(await screen.findByRole("button", { name: "PROJ-2" }))

    await waitFor(() =>
      expect(mocks.copyTextToClipboard).toHaveBeenCalledWith("PROJ-2")
    )
  })

  it("writes a request's result at the root pointer as the whole state", async () => {
    backend.answer("extensions_panel_request", {
      kind: "ok",
      value: { status: "Reloaded" },
    })
    const spec: PanelSpec = {
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["reload", "status"] },
        reload: {
          type: "Button",
          props: { label: "Reload" },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "load", resultPath: "" },
            },
          },
        },
        status: { type: "Text", props: { text: { $state: "/status" } } },
      },
    }
    renderPanel(panelView(spec, { status: "Open" }))

    fireEvent.click(await screen.findByRole("button", { name: "Reload" }))

    expect(await screen.findByText("Reloaded")).toBeInTheDocument()
  })

  it("keeps the panel's own state when only the spec is pushed", async () => {
    const spec: PanelSpec = {
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["input", "echo"] },
        input: {
          type: "Input",
          props: {
            label: "Filter",
            name: "filter",
            value: { $bindState: "/filter" },
          },
        },
        echo: { type: "Text", props: { text: { $state: "/filter" } } },
      },
    }
    const state = { filter: "" }
    const { push } = renderPanel(panelView(spec, state))
    fireEvent.change(await screen.findByLabelText("Filter"), {
      target: { value: "bug" },
    })
    expect(await screen.findByText("bug")).toBeInTheDocument()

    // A new spec, the same state object (the store keeps it on a spec-only
    // post).
    const next: PanelSpec = {
      ...spec,
      elements: {
        ...spec.elements,
        echo: { type: "Text", props: { text: { $state: "/filter" } } },
      },
    }
    push(panelView(next, state))

    await waitFor(() => expect(screen.getByText("bug")).toBeInTheDocument())
  })

  it("writes an answer that comes back after only the spec changed, without the old binding's follow-up", async () => {
    const spec = (label: string): PanelSpec => ({
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["load", "view", "done"] },
        load: {
          type: "Button",
          props: { label },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "load", resultPath: "/view" },
              onSuccess: { set: { "/done": "followed" } },
            },
          },
        },
        view: { type: "Text", props: { text: { $state: "/view" } } },
        done: { type: "Text", props: { text: { $state: "/done" } } },
      },
    })
    const state = { view: "idle", done: "" }
    const { push } = renderPanel(panelView(spec("Load"), state))
    const slow = backend.defer("extensions_panel_request")
    fireEvent.click(await screen.findByRole("button", { name: "Load" }))
    await waitFor(() => expect(slow.called).toBe(true))

    // The process posts the spec again (in another language): the state stays.
    push(panelView(spec("Laden"), state))
    expect(
      await screen.findByRole("button", { name: "Laden" })
    ).toBeInTheDocument()

    slow.resolve({ kind: "ok", value: "WEB-1" })
    expect(await screen.findByText("WEB-1")).toBeInTheDocument()
    expect(screen.queryByText("followed")).toBeNull()
  })

  it("writes an answer that comes back after the process posted the spec again with an equal state under a new object", async () => {
    const spec = (label: string): PanelSpec => ({
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["load", "view"] },
        load: {
          type: "Button",
          props: { label },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "load", resultPath: "/view" },
            },
          },
        },
        view: { type: "Text", props: { text: { $state: "/view" } } },
      },
    })
    const { push } = renderPanel(
      panelView(spec("Load"), { view: "idle", list: [{ key: "a" }] })
    )
    const slow = backend.defer("extensions_panel_request")
    fireEvent.click(await screen.findByRole("button", { name: "Load" }))
    await waitFor(() => expect(slow.called).toBe(true))

    // The process posts each localized spec with its idle state, rebuilt.
    push(panelView(spec("Laden"), { list: [{ key: "a" }], view: "idle" }))
    expect(
      await screen.findByRole("button", { name: "Laden" })
    ).toBeInTheDocument()

    slow.resolve({ kind: "ok", value: "WEB-1" })
    expect(await screen.findByText("WEB-1")).toBeInTheDocument()
  })

  for (const resultPath of ["/view", ""]) {
    it(`drops an answer that comes back after the process posted a new state with the spec (resultPath "${resultPath}")`, async () => {
      const spec = (label: string): PanelSpec => ({
        root: "main",
        elements: {
          main: { type: "Stack", props: {}, children: ["load", "view"] },
          load: {
            type: "Button",
            props: { label },
            on: {
              press: {
                action: "codeg.request",
                params: { name: "load", resultPath },
              },
            },
          },
          view: { type: "Text", props: { text: { $state: "/view" } } },
        },
      })
      const { push } = renderPanel(panelView(spec("Load"), { view: "idle" }))
      const slow = backend.defer("extensions_panel_request")
      fireEvent.click(await screen.findByRole("button", { name: "Load" }))
      await waitFor(() => expect(slow.called).toBe(true))

      // A new spec and a new state from the process.
      push(panelView(spec("Laden"), { view: "newer" }))
      expect(await screen.findByText("newer")).toBeInTheDocument()

      slow.resolve({
        kind: "ok",
        value: resultPath === "" ? { view: "older" } : "older",
      })
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20))
      })
      expect(screen.getByText("newer")).toBeInTheDocument()
      expect(screen.queryByText("older")).toBeNull()
    })
  }

  for (const resultPath of ["/view", ""]) {
    it(`drops an older answer when the process posts, with the spec, the state a newer answer already wrote (resultPath "${resultPath}")`, async () => {
      const button = (name: string, label: string) => ({
        type: "Button",
        props: { label },
        on: {
          press: { action: "codeg.request", params: { name, resultPath } },
        },
      })
      const spec = (suffix: string): PanelSpec => ({
        root: "main",
        elements: {
          main: {
            type: "Stack",
            props: {},
            children: ["older", "newer", "view"],
          },
          older: button("older", `Older${suffix}`),
          newer: button("newer", `Newer${suffix}`),
          view: { type: "Text", props: { text: { $state: "/view" } } },
        },
      })
      const answer = (view: string) => (resultPath === "" ? { view } : view)
      const { push } = renderPanel(panelView(spec(""), { view: "A" }))
      const older = backend.defer("extensions_panel_request")
      fireEvent.click(await screen.findByRole("button", { name: "Older" }))
      await waitFor(() => expect(older.called).toBe(true))
      const newer = backend.defer("extensions_panel_request")
      fireEvent.click(screen.getByRole("button", { name: "Newer" }))
      await waitFor(() => expect(newer.called).toBe(true))
      newer.resolve({ kind: "ok", value: answer("B") })
      expect(await screen.findByText("B")).toBeInTheDocument()

      // The process posts a new spec with state B: equal to what the panel
      // holds, but a state all the same.
      push(panelView(spec(" 2"), { view: "B" }))
      expect(
        await screen.findByRole("button", { name: "Older 2" })
      ).toBeInTheDocument()

      older.resolve({ kind: "ok", value: answer("A-old") })
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20))
      })
      expect(screen.getByText("B")).toBeInTheDocument()
      expect(screen.queryByText("A-old")).toBeNull()
    })
  }

  it("drops a failure that comes back after only the spec changed", async () => {
    const spec = (label: string): PanelSpec => ({
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["load", "view"] },
        load: {
          type: "Button",
          props: { label },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "load", resultPath: "/view" },
              onError: { set: { "/view": "failed" } },
            },
          },
        },
        view: { type: "Text", props: { text: { $state: "/view" } } },
      },
    })
    const state = { view: "idle" }
    const { push } = renderPanel(panelView(spec("Load"), state))
    const slow = backend.defer("extensions_panel_request")
    fireEvent.click(await screen.findByRole("button", { name: "Load" }))
    await waitFor(() => expect(slow.called).toBe(true))
    push(panelView(spec("Laden"), state))
    expect(
      await screen.findByRole("button", { name: "Laden" })
    ).toBeInTheDocument()

    slow.resolve({ kind: "error", error: { code: -32000, message: "boom" } })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(screen.getByText("idle")).toBeInTheDocument()
    expect(screen.queryByText("failed")).toBeNull()
  })

  it("applies the state the extension pushes", async () => {
    const { push } = renderPanel(panelView(issueSpec, { status: "Open" }))
    expect(await screen.findByText("Open")).toBeInTheDocument()

    push(panelView(issueSpec, { status: "Closed", result: "Resolved" }))

    expect(await screen.findByText("Closed")).toBeInTheDocument()
    expect(screen.getByText("Resolved")).toBeInTheDocument()
  })

  it("keeps a request's resultPath write when the extension pushes a state patch", async () => {
    backend.answer("extensions_panel_request", { kind: "ok", value: "CTX-1" })
    const spec: PanelSpec = {
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["ask", "ctx", "text"] },
        ask: {
          type: "Button",
          props: { label: "Ask" },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "context", resultPath: "/ctx" },
            },
          },
        },
        ctx: { type: "Text", props: { text: { $state: "/ctx" } } },
        text: { type: "Text", props: { text: { $state: "/view/text" } } },
      },
    }
    const { push } = renderPanel(panelView(spec, { view: { text: "FIRST" } }))
    expect(await screen.findByText("FIRST")).toBeInTheDocument()
    fireEvent.click(await screen.findByRole("button", { name: "Ask" }))
    expect(await screen.findByText("CTX-1")).toBeInTheDocument()

    // The backend's whole state after `ui/panelPost {state: {"/view/text":
    // "SECOND"}}`: it never had `/ctx`, which the panel wrote itself.
    push(panelView(spec, { view: { text: "SECOND" } }))

    expect(await screen.findByText("SECOND")).toBeInTheDocument()
    expect(screen.getByText("CTX-1")).toBeInTheDocument()
  })

  it("merges only what the process changed into the panel's state", () => {
    const before = {
      a: 1,
      gone: true,
      list: [1, 2],
      nested: { x: 1, y: 1 },
    }
    const after = {
      a: 2,
      list: [1, 2],
      nested: { x: 1, y: 2 },
      added: "new",
    }
    const current = {
      a: 1,
      gone: true,
      list: [1, 2, 3],
      nested: { x: 5, y: 1 },
      own: "mine",
    }
    expect(mergeProcessState(current, before, after)).toEqual({
      a: 2,
      list: [1, 2, 3],
      nested: { x: 5, y: 2 },
      added: "new",
      own: "mine",
    })
    // Untouched.
    expect(current.gone).toBe(true)
    // The same process state again (a new object): the panel's, as it is.
    expect(
      mergeProcessState(current, before, JSON.parse(JSON.stringify(before)))
    ).toBe(current)
    // A changed array is written whole.
    expect(
      mergeProcessState(current, before, { ...before, list: [9] }).list
    ).toEqual([9])
    // The panel replaced an object with a string (a `resultPath`): a patch
    // elsewhere keeps it, even though the process's state is a new copy.
    const replaced = { ...current, nested: "mine" }
    const copy = JSON.parse(JSON.stringify(before)) as typeof before
    expect(mergeProcessState(replaced, before, { ...copy, a: 3 }).nested).toBe(
      "mine"
    )
    // Changed under it by the process: the process's object wins.
    expect(
      mergeProcessState(replaced, before, {
        ...copy,
        nested: { x: 1, y: 9 },
      }).nested
    ).toEqual({ x: 1, y: 9 })
  })

  it("refuses a state patch that reaches into __proto__", async () => {
    const { push } = renderPanel(panelView(issueSpec, { status: "Open" }))
    expect(await screen.findByText("Open")).toBeInTheDocument()

    // What `JSON.parse` makes of a `__proto__` key: an own property.
    push(
      panelView(
        issueSpec,
        JSON.parse('{"status":"Hacked","__proto__":{"polluted":true}}')
      )
    )

    const notice = await screen.findByText(
      m.notice.forbidden.replace("{path}", "/__proto__")
    )
    expect(notice.closest("[data-ext-panel-notice]")).toHaveAttribute(
      "data-ext-panel-notice",
      "forbidden"
    )
    expect(screen.getByText("Open")).toBeInTheDocument()
    expect(screen.queryByText("Hacked")).not.toBeInTheDocument()
    expect(polluted()).toBeUndefined()

    // The next good state goes through.
    push(panelView(issueSpec, { status: "Closed" }))
    expect(await screen.findByText("Closed")).toBeInTheDocument()
  })

  it("refuses a $bindState write to a forbidden path", async () => {
    // Written into the spec: the spec is not drawn.
    const bound = (path: string): PanelSpec => ({
      root: "main",
      elements: {
        main: {
          type: "Input",
          props: {
            label: "Filter",
            name: "filter",
            value: { $bindState: path },
          },
        },
      },
    })
    const { unmount } = renderPanel(panelView(bound("/__proto__/polluted")))
    const problem = await screen.findByRole("alert")
    expect(problem).toHaveAttribute("data-ext-panel-problem", "forbidden")
    expect(problem).toHaveTextContent(
      m.problem.forbidden.replace("{path}", "/__proto__/polluted")
    )
    unmount()

    // A good binding writes through the same store.
    const spec: PanelSpec = {
      root: "main",
      elements: {
        main: { type: "Stack", props: {}, children: ["input", "echo"] },
        input: {
          type: "Input",
          props: {
            label: "Filter",
            name: "filter",
            value: { $bindState: "/filter" },
          },
        },
        echo: { type: "Text", props: { text: { $state: "/filter" } } },
      },
    }
    renderPanel(panelView(spec, {}))
    fireEvent.change(await screen.findByLabelText("Filter"), {
      target: { value: "bug" },
    })
    expect(await screen.findByText("bug")).toBeInTheDocument()

    // A path that gets there at run time is refused by the store itself:
    // what a binding, `setState` or a request's `resultPath` writes.
    const store = createPanelStore(spec, { filter: "bug" })
    const before = store.getSnapshot()
    store.set("/__proto__/polluted", true)
    expect(polluted()).toBeUndefined()
    expect(store.getStatus().notice).toEqual({
      kind: "forbidden",
      at: "/__proto__/polluted",
    })
    store.set("/filter", JSON.parse('{"__proto__":{"polluted":true}}'))
    expect(store.getStatus().notice).toEqual({
      kind: "forbidden",
      at: "/filter/__proto__",
    })
    expect(store.getSnapshot()).toBe(before)
    expect(polluted()).toBeUndefined()
  })

  it("refuses constructor and prototype path segments too", async () => {
    const store = createPanelStore(issueSpec, { status: "Open" })
    const before = store.getSnapshot()

    store.set("/constructor/prototype/polluted", true)
    expect(store.getStatus().notice).toEqual({
      kind: "forbidden",
      at: "/constructor/prototype/polluted",
    })
    store.update({ "/status": "Closed", "/rows/prototype": [] })
    expect(store.getStatus().notice).toEqual({
      kind: "forbidden",
      at: "/rows/prototype",
    })
    // Escaped tokens are decoded first, as json-render decodes them.
    store.set("/a~1b/constructor", 1)
    expect(store.get("/constructor")).toBeUndefined()
    expect(store.getSnapshot()).toBe(before)
    expect(polluted()).toBeUndefined()

    // In a spec, anywhere a state path is written: refused before drawing.
    renderPanel(
      panelView(
        buttonsSpec([
          {
            label: "Set",
            action: "setState",
            params: { statePath: "/prototype/polluted", value: true },
          },
        ])
      )
    )
    const problem = await screen.findByRole("alert")
    expect(problem).toHaveAttribute("data-ext-panel-problem", "forbidden")
    expect(screen.queryByRole("button", { name: "Set" })).toBeNull()
  })

  it("stops rendering a spec that exceeds the work budget", async () => {
    const listSpec: PanelSpec = {
      root: "list",
      elements: {
        list: {
          type: "Stack",
          props: {},
          repeat: { statePath: "/items" },
          children: ["row"],
        },
        row: { type: "Text", props: { text: { $item: "title" } } },
      },
    }
    const items = (count: number) =>
      Array.from({ length: count }, (_, index) => ({ title: `Item ${index}` }))

    // Over budget from the start: not drawn at all, not even in part.
    const { unmount } = renderPanel(panelView(listSpec, { items: items(6000) }))
    const problem = await screen.findByRole("alert")
    expect(problem).toHaveAttribute("data-ext-panel-problem", "overBudget")
    expect(screen.queryByText("Item 0")).toBeNull()
    unmount()

    // A state pushed over budget later: the last good one stays, with a
    // notice.
    const { push } = renderPanel(panelView(listSpec, { items: items(3) }))
    expect(await screen.findByText("Item 2")).toBeInTheDocument()
    push(panelView(listSpec, { items: items(6000) }))
    expect(await screen.findByText(m.notice.overBudget)).toBeInTheDocument()
    expect(screen.getByText("Item 2")).toBeInTheDocument()
    expect(screen.queryByText("Item 3")).toBeNull()
  })

  it("rejects a spec with an element cycle", async () => {
    const spec: PanelSpec = {
      root: "a",
      elements: {
        a: { type: "Stack", props: {}, children: ["b"] },
        b: { type: "Card", props: { title: "Loop" }, children: ["a"] },
      },
    }
    renderPanel(panelView(spec, {}))

    const problem = await screen.findByRole("alert")
    expect(problem).toHaveAttribute("data-ext-panel-problem", "cycle")
    expect(problem).toHaveTextContent(m.problem.cycle)
    expect(screen.queryByText("Loop")).toBeNull()
  })

  it("contains a rendering error in the panel", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    mocks.throwInRenderer = true
    renderPanel(panelView(issueSpec, { status: "Open" }))

    const problem = await screen.findByRole("alert")
    expect(problem).toHaveAttribute("data-ext-panel-problem", "crashed")
    // The page around the panel is still there.
    expect(screen.getByTestId("route")).toHaveTextContent("conversations")

    mocks.throwInRenderer = false
    fireEvent.click(screen.getByRole("button", { name: m.problem.retry }))
    expect(await screen.findByText("PROJ-123")).toBeInTheDocument()
    vi.mocked(console.error).mockRestore()
  })

  it("runs the openConversation, openFolder and openTask host actions", async () => {
    backend.answer("personal_agent_conversation_target", {
      conversation_id: 42,
      folder_id: 3,
      agent_type: "codex",
      title: "Fix the login",
    })
    backend.answer("work_task_get", { id: 9, folder_id: 7, title: "Ship it" })
    mocks.addFolderToWorkspaceById.mockResolvedValue({ id: 5, path: "/repo" })
    renderPanel(
      panelView(
        buttonsSpec([
          {
            label: "Conversation",
            action: "codeg.openConversation",
            params: { conversationId: "42" },
          },
          {
            label: "Folder",
            action: "codeg.openFolder",
            params: { folderId: "5" },
          },
          { label: "Task", action: "codeg.openTask", params: { taskId: "9" } },
        ])
      )
    )

    fireEvent.click(await screen.findByRole("button", { name: "Conversation" }))
    await waitFor(() =>
      expect(mocks.openTab).toHaveBeenCalledWith(
        3,
        42,
        "codex",
        false,
        "Fix the login"
      )
    )
    expect(
      backend.lastCall("personal_agent_conversation_target")?.args
    ).toEqual({ conversationId: 42 })

    fireEvent.click(screen.getByRole("button", { name: "Folder" }))
    await waitFor(() =>
      expect(mocks.openNewConversationTab).toHaveBeenCalledWith(5, "/repo")
    )
    expect(mocks.addFolderToWorkspaceById).toHaveBeenCalledWith(5)

    fireEvent.click(screen.getByRole("button", { name: "Task" }))
    await waitFor(() =>
      expect(screen.getByTestId("route")).toHaveTextContent("tasks")
    )
    expect(backend.lastCall("work_task_get")?.args).toEqual({ id: 9 })
    expect(peekTasksFocus()).toEqual({ folderId: 7, taskId: 9 })
    expect(mocks.toast.error).not.toHaveBeenCalled()
  })

  it("fills the composer with draftMessage without sending", async () => {
    const drafts: ComposerDraftRequest[] = []
    const unsubscribe = subscribeComposerDraft((request) => {
      drafts.push(request)
      return true
    })
    renderPanel(
      panelView(
        buttonsSpec([
          {
            label: "Draft here",
            action: "codeg.draftMessage",
            params: { text: "Look at PROJ-123" },
          },
          {
            label: "Draft there",
            action: "codeg.draftMessage",
            params: { text: "Ship it", conversationId: "42" },
          },
        ])
      )
    )

    fireEvent.click(await screen.findByRole("button", { name: "Draft here" }))
    fireEvent.click(screen.getByRole("button", { name: "Draft there" }))

    await waitFor(() => expect(drafts).toHaveLength(2))
    expect(drafts).toEqual([
      {
        target: { kind: "active" },
        text: "Look at PROJ-123",
        source: "acme.jira",
      },
      {
        target: { kind: "conversation", conversationId: 42 },
        text: "Ship it",
        source: "acme.jira",
      },
    ])
    // Nothing went to the backend: filled, not sent.
    expect(backend.calls).toEqual([])

    // Nobody to take it: the panel says so.
    unsubscribe()
    fireEvent.click(screen.getByRole("button", { name: "Draft here" }))
    await waitFor(() =>
      expect(mocks.toast.info).toHaveBeenCalledWith(m.action.noComposer)
    )
    expect(backend.calls).toEqual([])
  })

  it("opens openUrl in the system browser", async () => {
    renderPanel(
      panelView(
        buttonsSpec([
          {
            label: "Open issue",
            action: "codeg.openUrl",
            params: { url: "https://jira.example.com/browse/PROJ-123" },
          },
          {
            label: "Run script",
            action: "codeg.openUrl",
            params: { url: "javascript:alert(1)" },
          },
        ])
      )
    )

    fireEvent.click(await screen.findByRole("button", { name: "Open issue" }))
    await waitFor(() =>
      expect(mocks.openInSystemBrowser).toHaveBeenCalledWith(
        "https://jira.example.com/browse/PROJ-123"
      )
    )

    fireEvent.click(screen.getByRole("button", { name: "Run script" }))
    await waitFor(() =>
      expect(mocks.toast.error).toHaveBeenCalledWith(m.action.unsupportedUrl)
    )
    expect(mocks.openInSystemBrowser).toHaveBeenCalledTimes(1)
    expect(mocks.openWithOsHandler).not.toHaveBeenCalled()
  })

  it("opens the extension's own panel with launchPanel on a press", async () => {
    const board: PanelView = {
      key: "ext:acme.jira:board",
      panel: {
        id: "board",
        title: { en: "Board" },
        placements: ["page"],
        ui: "frame",
        entry: "ui/board.html",
      },
    }
    useExtensionsStore.setState({
      extensions: new Map([["acme.jira", { ...extension, panels: [board] }]]),
    })
    renderPanel(
      panelView(
        buttonsSpec([
          {
            label: "Open board",
            action: "codeg.launchPanel",
            params: { panel: "board", launch: { issue: "PROJ-123" } },
          },
          {
            label: "Open missing",
            action: "codeg.launchPanel",
            params: { panel: "missing" },
          },
          {
            label: "Open huge",
            action: "codeg.launchPanel",
            params: { panel: "board", launch: { text: "x".repeat(4100) } },
          },
        ])
      )
    )

    fireEvent.click(await screen.findByRole("button", { name: "Open board" }))
    await waitFor(() =>
      expect(screen.getByTestId("route")).toHaveTextContent("extension")
    )
    expect(useExtensionsStore.getState().pageTarget).toBe(board.key)
    expect(takeFrameLaunch(board.key, "page")).toEqual({
      id: expect.any(String),
      data: { issue: "PROJ-123" },
    })

    fireEvent.click(screen.getByRole("button", { name: "Open missing" }))
    await waitFor(() =>
      expect(mocks.toast.error).toHaveBeenCalledWith(m.action.launchFailed)
    )
    fireEvent.click(screen.getByRole("button", { name: "Open huge" }))
    await waitFor(() =>
      expect(mocks.toast.error).toHaveBeenCalledWith(m.action.launchTooLarge)
    )
    expect(takeFrameLaunch(board.key, "page")).toBeNull()
  })

  it("copies text with the copy host action", async () => {
    renderPanel(
      panelView(
        buttonsSpec([
          {
            label: "Copy key",
            action: "codeg.copy",
            params: { text: "PROJ-123" },
          },
        ])
      )
    )

    fireEvent.click(await screen.findByRole("button", { name: "Copy key" }))

    await waitFor(() =>
      expect(mocks.toast.success).toHaveBeenCalledWith(m.action.copied)
    )
    expect(mocks.copyTextToClipboard).toHaveBeenCalledWith("PROJ-123")
  })
})

describe("/codeg/context", () => {
  /** Shows the context and loads with it on every change of it. */
  const followSpec: PanelSpec = {
    root: "main",
    elements: {
      main: {
        type: "Stack",
        props: {},
        children: ["folder", "conversation", "view"],
        watch: {
          "/codeg/context": {
            action: "codeg.request",
            params: {
              name: "load",
              input: { $state: "/codeg/context" },
              resultPath: "/view",
            },
          },
        },
      },
      folder: {
        type: "Text",
        props: { text: { $template: "folder ${/codeg/context/folderId}" } },
      },
      conversation: {
        type: "Text",
        props: {
          text: { $template: "conversation ${/codeg/context/conversationId}" },
        },
      },
      view: { type: "Text", props: { text: { $state: "/view" } } },
    },
  }

  function Following({
    view,
    at,
    shown,
    placement = "workspace",
  }: {
    view: PanelView
    at: PanelContext | null
    shown?: boolean
    placement?: "workspace" | "page"
  }) {
    const panel = (
      <ExtensionPanel
        view={view}
        extension={extension}
        placement={placement}
        context={at}
      />
    )
    return (
      <NextIntlClientProvider locale="en" messages={messages}>
        <WorkbenchRouteProvider>
          {shown === undefined ? (
            panel
          ) : (
            <ExtensionPanelShownProvider shown={shown}>
              {panel}
            </ExtensionPanelShownProvider>
          )}
        </WorkbenchRouteProvider>
      </NextIntlClientProvider>
    )
  }

  const loads = () =>
    backend.callsTo("extensions_panel_request").map((call) => call.args)

  async function settled() {
    await act(async () => {
      for (let i = 0; i < 10; i += 1) await Promise.resolve()
    })
  }

  beforeEach(() => {
    backend.answer("extensions_panel_request", (args: unknown) => ({
      kind: "ok",
      value: `loaded ${JSON.stringify((args as { input: unknown }).input)}`,
    }))
  })

  it("is given when the panel is first shown and replaced on each switch", async () => {
    const view = panelView(followSpec)
    const at = { folderId: "3", conversationId: "42" }
    const { rerender } = render(<Following view={view} at={at} />)

    expect(await screen.findByText("folder 3")).toBeInTheDocument()
    expect(screen.getByText("conversation 42")).toBeInTheDocument()
    // The watch ran once, with the context, sent as the request's context
    // too.
    await waitFor(() => expect(loads()).toHaveLength(1))
    expect(loads()[0]).toEqual({
      key: PANEL_KEY,
      name: "load",
      input: at,
      context: at,
    })
    expect(
      await screen.findByText(`loaded ${JSON.stringify(at)}`)
    ).toBeInTheDocument()

    // Another folder: one more run.
    const folder = { folderId: "4", conversationId: "42" }
    rerender(<Following view={view} at={folder} />)
    expect(await screen.findByText("folder 4")).toBeInTheDocument()
    await waitFor(() => expect(loads()).toHaveLength(2))
    expect(loads()[1]).toMatchObject({ input: folder, context: folder })

    // Another conversation: one more.
    const conversation = { folderId: "4", conversationId: "43" }
    rerender(<Following view={view} at={conversation} />)
    expect(await screen.findByText("conversation 43")).toBeInTheDocument()
    await waitFor(() => expect(loads()).toHaveLength(3))
    expect(loads()[2]).toMatchObject({
      input: conversation,
      context: conversation,
    })

    // The same place again (a new object): nothing runs.
    rerender(<Following view={view} at={{ ...conversation }} />)
    await settled()
    expect(loads()).toHaveLength(3)
  })

  it("keeps the same object while the place does not change", async () => {
    const store = createPanelStore(issueSpec, null)
    expect(store.get("/codeg")).toBeUndefined()
    store.setContext({ folderId: "3", conversationId: null })
    const given = store.get("/codeg/context")
    expect(given).toEqual({ folderId: "3", conversationId: null })
    // Other writes and the process's states keep it as it is.
    store.set("/filter", "bug")
    store.load(issueSpec, { status: "Closed" })
    expect(store.get("/codeg/context")).toBe(given)
    expect(store.get("/filter")).toBe("bug")
    // A missing context is no folder and no conversation.
    store.setContext(null)
    expect(store.get("/codeg/context")).toEqual({
      folderId: null,
      conversationId: null,
    })
  })

  it("is given when the first spec arrives, then the watch runs", async () => {
    const at = { folderId: "3", conversationId: "42" }
    const { rerender } = render(<Following view={panelView(null)} at={at} />)
    await settled()
    expect(loads()).toHaveLength(0)

    rerender(<Following view={panelView(followSpec)} at={at} />)
    expect(await screen.findByText("folder 3")).toBeInTheDocument()
    await waitFor(() => expect(loads()).toHaveLength(1))
    expect(loads()[0]).toMatchObject({ input: at })
  })

  it("is not updated while the panel is hidden, and catches up when shown", async () => {
    const view = panelView(followSpec)
    const first = { folderId: "3", conversationId: "42" }
    const { rerender } = render(
      <Following view={view} at={first} shown={false} />
    )
    expect(await screen.findByText("folder")).toBeInTheDocument()
    await settled()
    expect(loads()).toHaveLength(0)

    // Switches while hidden: nothing.
    const second = { folderId: "4", conversationId: "42" }
    rerender(<Following view={view} at={second} shown={false} />)
    await settled()
    expect(loads()).toHaveLength(0)
    expect(screen.queryByText("folder 4")).toBeNull()

    // Shown: the context it has now, once.
    rerender(<Following view={view} at={second} shown />)
    expect(await screen.findByText("folder 4")).toBeInTheDocument()
    await waitFor(() => expect(loads()).toHaveLength(1))
    expect(loads()[0]).toMatchObject({ input: second })

    // Hidden, away and back: shown again, it is what it was: nothing runs.
    rerender(<Following view={view} at={second} shown={false} />)
    rerender(<Following view={view} at={first} shown={false} />)
    rerender(<Following view={view} at={second} shown={false} />)
    rerender(<Following view={view} at={second} shown />)
    await settled()
    expect(loads()).toHaveLength(1)

    // Hidden and moved on: shown again, it catches up.
    const third = { folderId: "4", conversationId: "50" }
    rerender(<Following view={view} at={second} shown={false} />)
    rerender(<Following view={view} at={third} shown={false} />)
    await settled()
    expect(loads()).toHaveLength(1)
    rerender(<Following view={view} at={third} shown />)
    expect(await screen.findByText("conversation 50")).toBeInTheDocument()
    await waitFor(() => expect(loads()).toHaveLength(2))
    expect(loads()[1]).toMatchObject({ input: third })
  })

  it("runs on a page unless its mount point keeps it hidden", async () => {
    const view = panelView(followSpec)
    const at = { folderId: "3", conversationId: "42" }
    // A page kept mounted behind another extension page: nothing runs.
    const { rerender } = render(
      <Following view={view} at={at} placement="page" shown={false} />
    )
    expect(await screen.findByText("folder")).toBeInTheDocument()
    await settled()
    expect(loads()).toHaveLength(0)

    // Shown again: it runs.
    rerender(<Following view={view} at={at} placement="page" shown />)
    await waitFor(() => expect(loads()).toHaveLength(1))
  })

  it("runs on a page with no mount point saying otherwise", async () => {
    const view = panelView(followSpec)
    const at = { folderId: "3", conversationId: "42" }
    render(<Following view={view} at={at} placement="page" />)
    await waitFor(() => expect(loads()).toHaveLength(1))
  })

  it("cancels an open confirmation when the panel leaves the screen", async () => {
    const at = { folderId: "3", conversationId: "42" }
    const spec: PanelSpec = {
      root: "ask",
      elements: {
        ask: {
          type: "Button",
          props: { label: "Act" },
          on: {
            press: {
              action: "codeg.request",
              params: { name: "act" },
              confirm: { title: "Act here?", message: "It acts here." },
            },
          },
        },
      },
    }
    const view = panelView(spec)
    const { rerender } = render(<Following view={view} at={at} shown />)
    fireEvent.click(await screen.findByRole("button", { name: "Act" }))
    expect(await screen.findByRole("alertdialog")).toBeInTheDocument()

    rerender(<Following view={view} at={at} shown={false} />)
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    rerender(<Following view={view} at={at} shown />)
    await settled()
    expect(screen.queryByRole("alertdialog")).toBeNull()
    expect(loads()).toEqual([])
  })

  it("refuses the panel's writes into /codeg", async () => {
    const at = { folderId: "3", conversationId: "42" }
    backend.answer("extensions_panel_request", { kind: "ok", value: "9" })
    const spec = buttonsSpec([
      {
        label: "Set",
        action: "setState",
        params: { statePath: "/codeg/context/folderId", value: "9" },
      },
      {
        label: "Load",
        action: "codeg.request",
        params: { name: "load", resultPath: "/codeg/context/folderId" },
      },
    ])
    const elements = spec.elements as Record<string, unknown>
    ;(elements.main as { children: string[] }).children.push("folder")
    elements.folder = {
      type: "Text",
      props: { text: { $template: "folder ${/codeg/context/folderId}" } },
    }
    render(<Following view={panelView(spec)} at={at} />)
    expect(await screen.findByText("folder 3")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Set" }))
    expect(
      await screen.findByText(
        m.notice.forbidden.replace("{path}", "/codeg/context/folderId")
      )
    ).toBeInTheDocument()
    expect(screen.getByText("folder 3")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }))
    fireEvent.click(screen.getByRole("button", { name: "Load" }))
    await waitFor(() => expect(loads()).toHaveLength(1))
    expect(
      await screen.findByText(
        m.notice.forbidden.replace("{path}", "/codeg/context/folderId")
      )
    ).toBeInTheDocument()
    expect(screen.getByText("folder 3")).toBeInTheDocument()

    // At the store: any write under /codeg, alone or in a batch.
    const store = createPanelStore(issueSpec, { status: "Open" })
    store.setContext(at)
    const before = store.getSnapshot()
    store.set("/codeg", {})
    expect(store.getStatus().notice).toEqual({
      kind: "forbidden",
      at: "/codeg",
    })
    store.update({ "/status": "Closed", "codeg/context": null })
    expect(store.getStatus().notice).toEqual({
      kind: "forbidden",
      at: "codeg/context",
    })
    expect(store.getSnapshot()).toBe(before)
  })

  it("keeps Codeg's /codeg over a whole state from elsewhere", () => {
    const at = { folderId: "3", conversationId: "42" }
    // The spec's initial state: its `codeg` is not taken, before or after
    // the context is given.
    const store = createPanelStore(
      { ...issueSpec, state: { status: "Open", codeg: { context: "mine" } } },
      null
    )
    expect(store.get("/status")).toBe("Open")
    expect(store.get("/codeg")).toBeUndefined()
    store.setContext(at)
    const given = store.get("/codeg")
    expect(given).toEqual({ context: at })

    // The process's state, first and as a patch later.
    store.load(issueSpec, { status: "Closed", codeg: { context: "mine" } })
    expect(store.get("/status")).toBe("Closed")
    expect(store.get("/codeg")).toBe(given)
    store.load(issueSpec, { status: "Done", codeg: { context: "again" } })
    expect(store.get("/status")).toBe("Done")
    expect(store.get("/codeg")).toBe(given)

    // A request's result at "".
    expect(store.replace({ view: "all", codeg: { context: "mine" } })).toBe(
      true
    )
    expect(store.get("/view")).toBe("all")
    expect(store.get("/status")).toBeUndefined()
    expect(store.get("/codeg")).toBe(given)
    expect(store.getStatus().notice).toBeNull()
  })
})
