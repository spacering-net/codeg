import { act, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const platform = vi.hoisted(() => ({ name: "macos" }))
vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
vi.mock("@/hooks/use-platform", () => ({
  detectPlatform: () => platform.name,
  usePlatform: () => platform.name,
}))
type DragHandler = (event: { payload: unknown }) => void
const webview = vi.hoisted(() => ({
  handlers: new Set<(event: { payload: unknown }) => void>(),
}))
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({
    onDragDropEvent: async (handler: DragHandler) => {
      webview.handlers.add(handler)
      return () => void webview.handlers.delete(handler)
    },
  }),
}))
const upload = vi.hoisted(() => vi.fn())
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  uploadLocalPathToRemote: upload,
}))
const toastError = vi.hoisted(() => vi.fn())
vi.mock("sonner", () => ({ toast: { error: toastError } }))

import { ExtensionFramePanel } from "@/components/extensions/frame"
import fragment from "@/i18n/extensions/FR.json"
import messages from "@/i18n/messages/en.json"
import {
  createMockTransport,
  type MockTransportMode,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  FrameDocument,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

const view: PanelView = {
  key: "ext:acme.jira:board",
  panel: {
    id: "board",
    title: { en: "Board" },
    placements: ["page"],
    ui: "frame",
    entry: "ui/board.html",
  },
}
const jira: ExtensionContributions = {
  instance: "acme.jira",
  activation: "a1",
  revision: { kind: "installed", contentSha256: "0".repeat(64) },
  version: "1.0.0",
  title: { en: "Jira" },
  media: {},
  themes: [],
  terminalThemes: [],
  quickMessages: [],
  automationTemplates: [],
  commands: [],
  panels: [view],
  statusBar: [],
  navBadges: [],
}
const DOC: FrameDocument = {
  frameId: "f-1",
  instance: "acme.jira",
  panel: "board",
  activation: "a1",
  html: "<!doctype html><html><body>board</body></html>",
  credential: "c0ffee",
  methods: [],
}

/** The iframe's box in the window, and what covers it, if anything does. */
const BOX = new DOMRect(100, 50, 400, 300)
let cover: Element | null = null

let drags: unknown[]

/** Shows the panel, connected, in a window of `mode`. */
async function show(mode: MockTransportMode = "tauri") {
  const backend = createMockTransport({ mode })
  backend.answer("extensions_frame_open", DOC)
  backend.answer("extensions_frame_close", null)
  backend.answer("extensions_frame_resource_base", "http://127.0.0.1:1/frame/")
  const shown = render(
    <NextIntlClientProvider
      locale="en"
      messages={{ ...messages, extensions: { FR: fragment.en } } as never}
    >
      <ExtensionFramePanel
        view={view}
        extension={jira}
        placement="page"
        context={null}
      />
    </NextIntlClientProvider>
  )
  const iframe = (await screen.findByTitle("Board")) as HTMLIFrameElement
  iframe.getBoundingClientRect = () => BOX
  vi.spyOn(document, "elementFromPoint").mockImplementation((x, y) =>
    x >= BOX.left && x <= BOX.right && y >= BOX.top && y <= BOX.bottom
      ? (cover ?? iframe)
      : document.body
  )
  drags = []
  // The host's end, by hand: what it posts is read at once.
  const listeners = new Set<(event: { data: unknown }) => void>()
  const hostEnd = {
    postMessage: (message: { method?: string; params?: unknown }) => {
      if (message.method === "frame/fileDrag") drags.push(message.params)
    },
    addEventListener: (_: string, fn: (event: { data: unknown }) => void) =>
      listeners.add(fn),
    removeEventListener: (_: string, fn: (event: { data: unknown }) => void) =>
      listeners.delete(fn),
    start: () => {},
    close: () => {},
  }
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
    ports: { value: [hostEnd] },
  })
  act(() => void window.dispatchEvent(event))
  /** The frame sends `frame/watchFileDrag`. */
  const ask = (value: unknown) => {
    for (const fn of [...listeners]) {
      fn({
        data: {
          jsonrpc: "2.0",
          method: "frame/watchFileDrag",
          params: { watch: value },
        },
      })
    }
  }
  const watch = (value: unknown) => act(async () => ask(value))
  return { shown, ask, watch }
}

async function heard(count = 1) {
  await waitFor(() => expect(webview.handlers.size).toBe(count))
}

function os(type: string, x = 0, y = 0, paths?: string[]) {
  act(() => {
    for (const handler of [...webview.handlers]) {
      handler({
        payload:
          type === "leave" ? { type } : { type, position: { x, y }, paths },
      })
    }
  })
}

beforeEach(() => {
  platform.name = "macos"
  cover = null
  webview.handlers.clear()
  upload.mockReset()
  toastError.mockReset()
  useExtensionsStore.setState({ extensions: new Map([["acme.jira", jira]]) })
})

afterEach(() => {
  resetExtensionsStore()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe("file drags over an iframe panel", () => {
  it("are heard only while the frame asks for them", async () => {
    const { watch } = await show()
    await watch("yes")
    expect(webview.handlers.size).toBe(0)
    await watch(true)
    await heard()
    await watch(true)
    expect(webview.handlers.size).toBe(1)
    await watch(false)
    expect(webview.handlers.size).toBe(0)
  })

  it("come as the frame's own, with the paths only at the drop", async () => {
    const { watch } = await show()
    await watch(true)
    await heard()
    os("enter", 10, 10, ["/Users/me/a.txt"])
    expect(drags).toEqual([])
    os("over", 110, 70)
    os("over", 110, 70)
    os("over", 120.6, 80)
    os("over", 10, 10)
    os("over", 130, 90)
    os("drop", 130, 90, ["/Users/me/a.txt", "/Users/me/b"])
    expect(drags).toEqual([
      { kind: "enter", x: 10, y: 20 },
      { kind: "over", x: 20, y: 30 },
      { kind: "leave" },
      { kind: "enter", x: 30, y: 40 },
      {
        kind: "drop",
        x: 30,
        y: 40,
        paths: ["/Users/me/a.txt", "/Users/me/b"],
      },
    ])
    // The drag is over: nothing more comes of it.
    os("over", 140, 90)
    expect(drags).toHaveLength(5)
  })

  it("are at the scaled position on Windows", async () => {
    platform.name = "windows"
    vi.stubGlobal("devicePixelRatio", 1.5)
    const { watch } = await show()
    await watch(true)
    await heard()
    os("drop", 300, 150, ["C:\\a.txt"])
    expect(drags).toEqual([
      { kind: "drop", x: 100, y: 50, paths: ["C:\\a.txt"] },
    ])
  })

  it("stay from a frame that is covered or not under the pointer", async () => {
    const { watch } = await show()
    await watch(true)
    await heard()
    os("enter", 110, 70, ["/a.txt"])
    os("drop", 10, 10, ["/a.txt"])
    expect(drags).toEqual([{ kind: "enter", x: 10, y: 20 }, { kind: "leave" }])

    drags.length = 0
    cover = document.createElement("div")
    os("enter", 110, 70, ["/a.txt"])
    os("over", 120, 70)
    os("drop", 120, 70, ["/a.txt"])
    expect(drags).toEqual([])
  })

  it("are only those with files", async () => {
    platform.name = "linux"
    const { watch } = await show()
    await watch(true)
    await heard()
    // A row of the page's own file tree, then a link from a browser.
    for (const paths of [[], ["https://example.com/a"]]) {
      os("enter", 110, 70, paths)
      os("over", 120, 70)
      os("drop", 120, 70, paths)
    }
    expect(drags).toEqual([])
    os("drop", 120, 70, ["https://example.com/a", "/home/me/a.txt"])
    expect(drags).toEqual([
      { kind: "drop", x: 20, y: 20, paths: ["/home/me/a.txt"] },
    ])
  })

  it("do not reach a frame whose extension moved on", async () => {
    const { watch } = await show()
    await watch(true)
    await heard()
    // As the drop comes before React has drawn the change.
    act(() => {
      useExtensionsStore.setState({
        extensions: new Map([["acme.jira", { ...jira, activation: "a2" }]]),
      })
      for (const handler of [...webview.handlers]) {
        handler({
          payload: {
            type: "drop",
            position: { x: 110, y: 70 },
            paths: ["/a.txt"],
          },
        })
      }
    })
    expect(drags).toEqual([])
    await waitFor(() => expect(webview.handlers.size).toBe(0))
  })

  it("upload the files first in a remote workspace", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    const { shown, ask, watch } = await show("remote")
    await watch(true)
    await heard()
    const settle: Record<string, (fail?: boolean) => void> = {}
    upload.mockImplementation(
      (path: string) =>
        new Promise((resolve, reject) => {
          settle[path] = (fail) =>
            fail
              ? reject(new Error("offline"))
              : resolve({ path: `/srv${path}`, name: path, size: 1 })
        })
    )
    os("enter", 110, 70, ["/a", "/b", "/c"])
    os("drop", 110, 70, ["/a", "/b", "/c"])
    expect(upload).toHaveBeenCalledWith("/a", null)
    expect(drags).toEqual([{ kind: "enter", x: 10, y: 20 }, { kind: "leave" }])
    await act(async () => {
      settle["/c"]()
      settle["/b"](true)
      settle["/a"]()
    })
    expect(drags.slice(2)).toEqual([
      { kind: "drop", x: 10, y: 20, paths: ["/srv/a", "/srv/c"] },
    ])
    expect(toastError).toHaveBeenCalledTimes(1)
    expect(toastError.mock.calls[0][0]).toContain("b")

    // None uploaded: no drop.
    os("drop", 110, 70, ["/b"])
    await act(async () => settle["/b"](true))
    expect(drags).toHaveLength(3)

    // The frame stopped listening meanwhile, even if it began again, and
    // before React has drawn either.
    os("drop", 110, 70, ["/a"])
    await act(async () => {
      ask(false)
      ask(true)
      settle["/a"]()
      for (let i = 0; i < 10; i += 1) await Promise.resolve()
      expect(drags).toHaveLength(3)
    })
    expect(drags).toHaveLength(3)
    await heard()

    // The panel went away meanwhile.
    os("drop", 110, 70, ["/a"])
    shown.unmount()
    await act(async () => settle["/a"]())
    expect(drags).toHaveLength(3)
  })

  it("upload nothing for a frame whose extension moved on", async () => {
    const { watch } = await show("remote")
    await watch(true)
    await heard()
    act(() => {
      useExtensionsStore.setState({
        extensions: new Map([["acme.jira", { ...jira, activation: "a2" }]]),
      })
      for (const handler of [...webview.handlers]) {
        handler({
          payload: {
            type: "drop",
            position: { x: 110, y: 70 },
            paths: ["/a.txt"],
          },
        })
      }
    })
    expect(upload).not.toHaveBeenCalled()
  })
})
