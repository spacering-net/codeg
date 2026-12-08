import {
  act,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  FileLikeWorkspaceTab,
  FileWorkspaceTab,
  WorkspaceActionsValue,
} from "@/contexts/workspace-context"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
vi.mock("@/hooks/use-platform", () => ({
  detectPlatform: () => "macos",
  usePlatform: () => "macos",
}))

/**
 * The workspace, in memory: the tabs, and the three buffer actions the
 * viewer uses. The revisions are the real `createFileTabBuffers` over these
 * tabs; `update` is `updateFileTabContent`'s rule (no change while loading
 * or read-only; dirty against the saved text).
 */
const ws = vi.hoisted(() => ({
  tabs: [] as FileWorkspaceTab[],
  actions: null as Pick<
    WorkspaceActionsValue,
    "fileTabBuffer" | "tryUpdateFileTabContent" | "saveFileTab"
  > | null,
}))

vi.mock("@/contexts/workspace-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/workspace-context")>()),
  useWorkspaceActions: () => ws.actions,
  useWorkspaceFileTabs: () => ({
    fileTabs: ws.tabs,
    allFileTabs: ws.tabs,
    activeFileTabId: null,
    activeFileTab: null,
    activeFilePath: null,
    previewFileTabIds: new Set<string>(),
    pendingFileReveal: null,
  }),
}))

import frFragment from "@/i18n/extensions/FR.json"
import b5Fragment from "@/i18n/extensions/B5.json"
import u3Fragment from "@/i18n/extensions/U3.json"
import { createFileTabBuffers } from "@/contexts/workspace-context"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  FileViewerContribution,
  FrameDocument,
  MountDeclarations,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  answerFileViewerCall,
  compileGlob,
  ExtensionFileViewer,
  ExtensionFileViewerSwitch,
  fileViewerKey,
  fileViewerPath,
  getFileViewerChoice,
  globMatches,
  pruneFileViewerChoices,
  resetFileViewerChoices,
  setFileViewerChoice,
  useExtensionFileViewers,
  useFileTabViewers,
  type ExtensionFileViewerChoice,
} from "./file-viewers"

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const FOLDER = { id: 3, name: "codeg", path: "/work/codeg" }
const TAB_ID = "file:/work/codeg/data/a.csv"
const TEXT = "a,b\n1,2\n"

function fileTab(over: Partial<FileLikeWorkspaceTab> = {}): FileWorkspaceTab {
  return {
    id: TAB_ID,
    kind: "file",
    folderId: null,
    title: "a.csv",
    description: null,
    path: "/work/codeg/data/a.csv",
    language: "plaintext",
    content: TEXT,
    savedContent: TEXT,
    loading: false,
    isDirty: false,
    readonly: false,
    ...over,
  }
}

const tableView: PanelView = {
  key: "ext:acme.csv:table",
  panel: {
    id: "table",
    title: { en: "Table" },
    placements: [],
    ui: "frame",
    entry: "ui/table.html",
  },
}

const tableViewer: FileViewerContribution = {
  id: "table",
  title: { en: "Table" },
  patterns: ["**/*.csv", "**/*.tsv"],
  panel: "table",
  writable: true,
}

type WithMounts = ExtensionContributions & { mounts: MountDeclarations }

function extension(
  instance: string,
  fileViewers: FileViewerContribution[],
  over: Partial<ExtensionContributions> = {}
): WithMounts {
  return {
    instance,
    activation: `${instance}-1`,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: instance },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [{ ...tableView, key: `ext:${instance}:table` }],
    statusBar: [],
    navBadges: [],
    mounts: { fileViewers },
    ...over,
  }
}

function setExtensions(enabled: boolean, ...list: ExtensionContributions[]) {
  act(() => {
    useExtensionsStore.setState({
      enabled,
      extensions: new Map(list.map((entry) => [entry.instance, entry])),
    })
  })
}

const DOC: FrameDocument = {
  frameId: "f-1",
  instance: "acme.csv",
  panel: "table",
  activation: "acme.csv-1",
  html: "<!doctype html><html><body>table</body></html>",
  credential: "c0ffee",
  methods: ["storage/get"],
}

/** The host's end of the frame's `MessageChannel` (as in the FR tests). */
class FakePort {
  sent: Record<string, unknown>[] = []
  private readonly listeners = new Set<(event: { data: unknown }) => void>()

  postMessage(message: Record<string, unknown>) {
    this.sent.push(message)
  }
  addEventListener(
    _type: string,
    listener: (event: { data: unknown }) => void
  ) {
    this.listeners.add(listener)
  }
  removeEventListener(
    _type: string,
    listener: (event: { data: unknown }) => void
  ) {
    this.listeners.delete(listener)
  }
  start() {}
  close() {}
  receive(message: unknown) {
    for (const listener of [...this.listeners]) listener({ data: message })
  }
  answer(id: number) {
    return this.sent.find((message) => message.id === id)
  }
}

let backend: MockTransport

function installBackend() {
  backend = createMockTransport({ mode: "tauri" })
  backend.answer("extensions_frame_open", DOC)
  backend.answer("extensions_frame_close", null)
  backend.answer(
    "extensions_frame_resource_base",
    "http://127.0.0.1:4555/frame/"
  )
}

/** The in-memory workspace over `tabs`; `save` answers the save flow. */
function installWorkspace(
  tabs: FileWorkspaceTab[],
  save: (tabId: string) => Promise<boolean> = async () => true
) {
  ws.tabs = tabs
  const buffers = createFileTabBuffers({
    tabs: () => ws.tabs,
    update: (tabId, content) => {
      ws.tabs = ws.tabs.map((tab) => {
        if (tab.id !== tabId || tab.kind !== "file") return tab
        if (tab.loading || tab.readonly || tab.content === content) return tab
        return {
          ...tab,
          content,
          isDirty: content !== (tab.savedContent ?? ""),
        }
      })
    },
  })
  const saveFileTab = vi.fn((tabId: string) => save(tabId))
  ws.actions = {
    fileTabBuffer: buffers.read,
    tryUpdateFileTabContent: buffers.tryUpdate,
    saveFileTab,
  }
  return saveFileTab
}

function currentTab(): FileLikeWorkspaceTab {
  const tab = ws.tabs.find((candidate) => candidate.id === TAB_ID)
  if (!tab || tab.kind === "browser") throw new Error("no file tab")
  return tab
}

const messages = {
  extensions: { FR: frFragment.en, B5: b5Fragment.en, U3: u3Fragment.en },
}

function WithIntl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={messages}>
      {children}
    </NextIntlClientProvider>
  )
}

function choiceOf(
  instance: string,
  viewer: FileViewerContribution = tableViewer
): ExtensionFileViewerChoice {
  return { instance, viewer }
}

/** Renders the viewer, waits for its frame and connects the port. */
async function openViewer(viewer: FileViewerContribution = tableViewer) {
  setExtensions(true, extension("acme.csv", [viewer]))
  render(
    <WithIntl>
      <ExtensionFileViewer
        tabId={TAB_ID}
        choice={choiceOf("acme.csv", viewer)}
      />
    </WithIntl>
  )
  const iframe = (await screen.findByTitle("Table")) as HTMLIFrameElement
  const port = new FakePort()
  const event = new Event("message")
  Object.defineProperties(event, {
    data: {
      value: {
        type: "codeg-frame-hello",
        version: 1,
        credential: DOC.credential,
      },
    },
    source: { value: iframe.contentWindow },
    ports: { value: [port] },
    origin: { value: "null" },
  })
  act(() => {
    window.dispatchEvent(event)
  })
  return port
}

/** The frame calls `method` and waits for the answer. */
async function call(
  port: FakePort,
  id: number,
  method: string,
  params?: unknown
): Promise<Record<string, unknown>> {
  port.receive({ jsonrpc: "2.0", id, method, params })
  await waitFor(() => expect(port.answer(id)).toBeDefined())
  return port.answer(id) as Record<string, unknown>
}

beforeEach(() => {
  installBackend()
  installWorkspace([fileTab()])
  useAppWorkspaceStore.setState({ allFolders: [FOLDER] } as never)
})

afterEach(() => {
  resetFileViewerChoices()
  resetExtensionsStore()
  resetAppWorkspaceStore()
})

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("useExtensionFileViewers", () => {
  it("matches a file's folder-relative path against every viewer's globs", () => {
    const chart: FileViewerContribution = {
      id: "chart",
      title: { en: "Chart" },
      patterns: ["data/*.csv"],
      panel: "table",
    }
    const markdown: FileViewerContribution = {
      id: "slides",
      title: { en: "Slides" },
      patterns: ["*.md"],
      panel: "table",
    }
    setExtensions(
      true,
      extension("acme.csv", [tableViewer, markdown]),
      extension("acme.charts", [chart])
    )

    // The tab's absolute path, relative to the folder that owns it.
    const path = fileViewerPath(fileTab(), [FOLDER])
    expect(path).toBe("data/a.csv")

    const { result, rerender } = renderHook(
      ({ path }: { path: string | null }) => useExtensionFileViewers(path),
      { initialProps: { path } }
    )
    expect(
      result.current.map((choice) => [choice.instance, choice.viewer.id])
    ).toEqual([
      ["acme.csv", "table"],
      ["acme.charts", "chart"],
    ])

    rerender({ path: "notes/readme.md" })
    expect(result.current).toEqual([])
    rerender({ path: "readme.md" })
    expect(result.current.map((choice) => choice.viewer.id)).toEqual(["slides"])

    // A file in no folder, and the tabs no viewer shows, match nothing.
    expect(
      fileViewerPath(fileTab({ path: "/elsewhere/a.csv" }), [FOLDER])
    ).toBeNull()
    expect(
      fileViewerPath(
        fileTab({ language: "image", path: "/work/codeg/a.png" }),
        [FOLDER]
      )
    ).toBeNull()
    expect(
      fileViewerPath(fileTab({ path: "/work/codeg/report.xlsx" }), [FOLDER])
    ).toBeNull()
    expect(
      fileViewerPath(fileTab({ kind: "diff", path: "/work/codeg/a.csv" }), [
        FOLDER,
      ])
    ).toBeNull()

    // Windows: separators and the drive letter's case are normalized; the
    // relative path keeps the file's own case.
    expect(
      fileViewerPath(fileTab({ path: "c:\\Work\\codeg\\Data\\a.csv" }), [
        { id: 1, path: "C:/Work/codeg" },
      ])
    ).toBe("Data/a.csv")
  })

  it("answers nothing while extensions are off", () => {
    setExtensions(false, extension("acme.csv", [tableViewer]))
    const { result } = renderHook(() => useExtensionFileViewers("data/a.csv"))
    expect(result.current).toEqual([])

    // A choice recorded earlier does not show the viewer either.
    setFileViewerChoice(TAB_ID, fileViewerKey(choiceOf("acme.csv")))
    const tab = renderHook(() => useFileTabViewers(fileTab()))
    expect(tab.result.current).toEqual({
      path: null,
      viewers: [],
      chosen: null,
    })

    // Nothing is drawn in the header, and nothing was asked of the backend.
    const { container } = render(
      <WithIntl>
        <ExtensionFileViewerSwitch
          tabId={TAB_ID}
          viewers={tab.result.current}
        />
        <ExtensionFileViewer tabId={TAB_ID} choice={choiceOf("acme.csv")} />
      </WithIntl>
    )
    expect(container).toBeEmptyDOMElement()
    expect(backend.commands()).toEqual([])
  })

  it("compiles globs: ** spans segments, * and ? stay in one, braces, escapes", () => {
    expect(globMatches("**/*.csv", "a.csv")).toBe(true)
    expect(globMatches("**/*.csv", "x/y/a.csv")).toBe(true)
    expect(globMatches("**/*.csv", "a.csvx")).toBe(false)
    expect(globMatches("*.csv", "a.csv")).toBe(true)
    expect(globMatches("*.csv", "data/a.csv")).toBe(false)
    expect(globMatches("data/**", "data/x/y.txt")).toBe(true)
    expect(globMatches("?.md", "a.md")).toBe(true)
    expect(globMatches("?.md", "ab.md")).toBe(false)
    expect(globMatches("{src,lib}/**/*.{ts,tsx}", "src/a.tsx")).toBe(true)
    expect(globMatches("{src,lib}/**/*.{ts,tsx}", "lib/x/y.ts")).toBe(true)
    expect(globMatches("{src,lib}/**/*.{ts,tsx}", "test/a.ts")).toBe(false)
    expect(globMatches("{a,{b,c}d}.txt", "cd.txt")).toBe(true)
    // Regular expression syntax is literal text.
    expect(globMatches("a+b(1).csv", "a+b(1).csv")).toBe(true)
    expect(globMatches("a+b(1).csv", "aab1.csv")).toBe(false)
    expect(globMatches("[x]|y.md", "[x]|y.md")).toBe(true)
    expect(globMatches("[x]|y.md", "x.md")).toBe(false)
    expect(globMatches("a{b.txt", "a{b.txt")).toBe(true)
    expect(globMatches("a}b.txt", "a}b.txt")).toBe(true)
    // A leading slash is dropped; case matters.
    expect(globMatches("/README.md", "README.md")).toBe(true)
    expect(globMatches("*.CSV", "a.csv")).toBe(false)
    // One expression per pattern.
    expect(compileGlob("**/*.csv")).toBe(compileGlob("**/*.csv"))
    // Unmatched braces stay cheap (no backtracking over alternatives).
    expect(globMatches("{".repeat(200), "{".repeat(200))).toBe(true)
  })

  it("falls back to Codeg's view when the chosen viewer's extension goes away or stops matching", () => {
    setExtensions(true, extension("acme.csv", [tableViewer]))
    setFileViewerChoice(TAB_ID, fileViewerKey(choiceOf("acme.csv")))
    const { result, rerender } = renderHook(
      ({ tab }: { tab: FileWorkspaceTab }) => useFileTabViewers(tab),
      { initialProps: { tab: fileTab() } }
    )
    expect(result.current.chosen?.viewer.id).toBe("table")

    // Renamed to a name no pattern matches.
    rerender({ tab: fileTab({ path: "/work/codeg/data/a.json" }) })
    expect(result.current.chosen).toBeNull()
    rerender({ tab: fileTab() })
    expect(result.current.chosen?.viewer.id).toBe("table")

    // The extension was disabled.
    setExtensions(true)
    expect(result.current.chosen).toBeNull()
    expect(result.current.viewers).toEqual([])
  })

  it("keeps a choice per tab and drops the choices of closed tabs", () => {
    setFileViewerChoice("tab-a", "ext:acme.csv:table")
    setFileViewerChoice("tab-b", "ext:acme.charts:chart")
    expect(getFileViewerChoice("tab-a")).toBe("ext:acme.csv:table")
    expect(getFileViewerChoice("tab-b")).toBe("ext:acme.charts:chart")

    pruneFileViewerChoices(["tab-b"])
    expect(getFileViewerChoice("tab-a")).toBeNull()
    expect(getFileViewerChoice("tab-b")).toBe("ext:acme.charts:chart")

    setFileViewerChoice("tab-b", null)
    expect(getFileViewerChoice("tab-b")).toBeNull()
  })
})

describe("ExtensionFileViewer", () => {
  it("answers fileViewer/read with the buffer's content and revision", async () => {
    installWorkspace([fileTab({ content: "x,y\n", isDirty: true })])
    const port = await openViewer()

    // The frame learns it may make the mount calls.
    const ready = port.sent.find((message) => message.method === "frame/ready")
    expect((ready?.params as { methods: string[] }).methods).toEqual([
      "storage/get",
      "fileViewer/read",
      "fileViewer/write",
      "timelineItem/read",
    ])

    // The buffer's text, unsaved edit included.
    expect(await call(port, 1, "fileViewer/read", {})).toEqual({
      jsonrpc: "2.0",
      id: 1,
      result: {
        path: "data/a.csv",
        content: "x,y\n",
        revision: 1,
        writable: true,
      },
    })
    // Read again without a change: the same revision.
    expect((await call(port, 2, "fileViewer/read")).result).toMatchObject({
      revision: 1,
    })

    // A timeline item's call is not a file viewer's.
    expect((await call(port, 3, "timelineItem/read", {})).error).toMatchObject({
      code: -32601,
    })

    // None of it went to the backend; other requests still do.
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(0)
    backend.answerOnce("extensions_frame_call", { kind: "ok", value: 7 })
    expect((await call(port, 4, "storage/get", {})).result).toBe(7)
    expect(
      backend.callsTo("extensions_frame_call").map((c) => c.args.method)
    ).toEqual(["storage/get"])
  })

  it("applies fileViewer/write to the buffer and refuses a stale base revision with conflict", async () => {
    const save = installWorkspace([fileTab()])
    const port = await openViewer()
    const first = (await call(port, 1, "fileViewer/read", {})).result as {
      revision: number
    }

    const written = await call(port, 2, "fileViewer/write", {
      content: "a,b\n3,4\n",
      baseRevision: first.revision,
    })
    const revision = (written.result as { revision: number }).revision
    expect(revision).toBeGreaterThan(first.revision)
    expect(currentTab().content).toBe("a,b\n3,4\n")
    expect(currentTab().isDirty).toBe(true)
    expect(save).not.toHaveBeenCalled()

    // Written against the old revision: refused, the buffer untouched.
    const stale = await call(port, 3, "fileViewer/write", {
      content: "lost\n",
      baseRevision: first.revision,
    })
    expect(stale.error).toMatchObject({ code: -32003 })
    expect(currentTab().content).toBe("a,b\n3,4\n")

    // The same text again: nothing changes, the revision stays.
    expect(
      (
        await call(port, 4, "fileViewer/write", {
          content: "a,b\n3,4\n",
          baseRevision: revision,
        })
      ).result
    ).toEqual({ revision })

    // Malformed params.
    for (const [id, params] of [
      [5, { content: 1, baseRevision: revision }],
      [6, { content: "x", baseRevision: -1 }],
      [7, { content: "x", baseRevision: 1.5 }],
      [8, { content: "x", baseRevision: revision, save: "yes" }],
      [9, null],
    ] as const) {
      expect(
        (await call(port, id, "fileViewer/write", params)).error
      ).toMatchObject({ code: -32602 })
    }
    expect(currentTab().content).toBe("a,b\n3,4\n")
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(0)
  })

  it("refuses writes from a viewer that is not writable", async () => {
    const viewer = { ...tableViewer, writable: false }
    const port = await openViewer(viewer)
    const read = (await call(port, 1, "fileViewer/read", {})).result as {
      revision: number
      writable: boolean
    }
    expect(read.writable).toBe(false)

    const refused = await call(port, 2, "fileViewer/write", {
      content: "x",
      baseRevision: read.revision,
    })
    expect(refused.error).toMatchObject({ code: -32001 })
    expect(currentTab().content).toBe(TEXT)
  })

  it("refuses writes to a read-only file, even from a writable viewer", async () => {
    installWorkspace([fileTab({ readonly: true })])
    const port = await openViewer()
    const read = (await call(port, 1, "fileViewer/read", {})).result as {
      revision: number
      writable: boolean
    }
    expect(read.writable).toBe(false)
    expect(
      (
        await call(port, 2, "fileViewer/write", {
          content: "x",
          baseRevision: read.revision,
        })
      ).error
    ).toMatchObject({ code: -32007 })
    expect(currentTab().content).toBe(TEXT)
  })

  it("saves through the normal save flow only when asked", async () => {
    let saveResult = true
    const save = installWorkspace([fileTab()], async () => saveResult)
    const port = await openViewer()
    const read = (await call(port, 1, "fileViewer/read", {})).result as {
      revision: number
    }

    const plain = await call(port, 2, "fileViewer/write", {
      content: "one\n",
      baseRevision: read.revision,
      save: false,
    })
    expect(save).not.toHaveBeenCalled()

    const saved = await call(port, 3, "fileViewer/write", {
      content: "two\n",
      baseRevision: (plain.result as { revision: number }).revision,
      save: true,
    })
    expect(saved.result).toMatchObject({ revision: expect.any(Number) })
    // The tab's own save, never forced.
    expect(save.mock.calls).toEqual([[TAB_ID]])

    // A failed save: an error, and the text stays in the buffer.
    saveResult = false
    const failed = await call(port, 4, "fileViewer/write", {
      content: "three\n",
      baseRevision: (saved.result as { revision: number }).revision,
      save: true,
    })
    expect(failed.error).toMatchObject({ code: -32004 })
    expect(currentTab().content).toBe("three\n")
    expect(save).toHaveBeenCalledTimes(2)
  })

  it("moves the revision on an external reload so an older write is refused", async () => {
    const port = await openViewer()
    const before = (await call(port, 1, "fileViewer/read", {})).result as {
      revision: number
    }

    // The watcher reloaded the clean tab from disk.
    ws.tabs = [fileTab({ content: "from disk\n", savedContent: "from disk\n" })]

    const after = (await call(port, 2, "fileViewer/read", {})).result as {
      revision: number
      content: string
    }
    expect(after.content).toBe("from disk\n")
    expect(after.revision).toBeGreaterThan(before.revision)
    expect(
      (
        await call(port, 3, "fileViewer/write", {
          content: "mine\n",
          baseRevision: before.revision,
        })
      ).error
    ).toMatchObject({ code: -32003 })
    expect(currentTab().content).toBe("from disk\n")
  })

  it("answers notFound once the tab is gone", async () => {
    const port = await openViewer()
    ws.tabs = []
    expect((await call(port, 1, "fileViewer/read", {})).error).toMatchObject({
      code: -32002,
    })
  })

  it("shows the loading state, not the frame, while the file first loads", async () => {
    installWorkspace([fileTab({ loading: true, content: "" })])
    setExtensions(true, extension("acme.csv", [tableViewer]))
    render(
      <WithIntl>
        <ExtensionFileViewer tabId={TAB_ID} choice={choiceOf("acme.csv")} />
      </WithIntl>
    )
    expect(screen.getByText(b5Fragment.en.loading)).toBeInTheDocument()
    expect(screen.queryByTitle("Table")).toBeNull()
    await act(async () => {
      await Promise.resolve()
    })
    expect(backend.callsTo("extensions_frame_open")).toHaveLength(0)
  })
})

describe("createFileTabBuffers", () => {
  it("moves the revision with the text and writes only against the current one", () => {
    let tabs: FileWorkspaceTab[] = [fileTab()]
    const buffers = createFileTabBuffers({
      tabs: () => tabs,
      update: (tabId, content) => {
        tabs = tabs.map((tab) =>
          tab.id === tabId &&
          tab.kind === "file" &&
          !tab.loading &&
          !tab.readonly
            ? { ...tab, content }
            : tab
        )
      },
    })

    const first = buffers.read(TAB_ID)
    expect(first).toMatchObject({ content: TEXT, revision: 1, readonly: false })

    // A keystroke elsewhere moves it.
    tabs = [fileTab({ content: "typed" })]
    expect(buffers.read(TAB_ID)?.revision).toBe(2)
    expect(buffers.tryUpdate(TAB_ID, 1, "x")).toEqual({
      ok: false,
      reason: "conflict",
    })
    expect(buffers.tryUpdate(TAB_ID, 2, "x")).toEqual({ ok: true, revision: 3 })
    expect(tabs[0]).toMatchObject({ content: "x" })

    // Same text: no new revision.
    expect(buffers.tryUpdate(TAB_ID, 3, "x")).toEqual({ ok: true, revision: 3 })

    // Read-only, reloading, gone.
    tabs = [fileTab({ content: "x", readonly: true })]
    expect(buffers.tryUpdate(TAB_ID, 3, "y")).toEqual({
      ok: false,
      reason: "readonly",
    })
    tabs = [fileTab({ content: "x", loading: true })]
    expect(buffers.tryUpdate(TAB_ID, 3, "y")).toEqual({
      ok: false,
      reason: "loading",
    })
    tabs = []
    expect(buffers.read(TAB_ID)).toBeNull()
    expect(buffers.tryUpdate(TAB_ID, 3, "y")).toEqual({
      ok: false,
      reason: "missing",
    })

    // Opened again: a revision it never had before.
    tabs = [fileTab({ content: "x" })]
    expect(buffers.read(TAB_ID)?.revision).toBe(4)
  })
})

describe("answerFileViewerCall", () => {
  it("rejects calls it does not serve with method_not_found", async () => {
    const target = {
      tabId: TAB_ID,
      writable: true,
      buffer: () => null,
      tryUpdate: () => ({ ok: false as const, reason: "missing" as const }),
      save: async () => true,
      folders: () => [FOLDER],
    }
    await expect(
      answerFileViewerCall(target, "timelineItem/read", {})
    ).rejects.toMatchObject({ code: -32601 })
  })
})
