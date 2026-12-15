import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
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
// Where the window calls (`ui/openUrl`, `ui/open`, `ui/launchPanel`) land.
const links = vi.hoisted(() => ({
  browser: vi.fn<(url: string) => Promise<void>>(() => Promise.resolve()),
  os: vi.fn<(url: string) => Promise<void>>(() => Promise.resolve()),
}))
vi.mock("@/lib/link-open", () => ({
  openInSystemBrowser: links.browser,
  openWithOsHandler: links.os,
}))
const nav = vi.hoisted(() => ({
  route: null as {
    routeId: string
    isConversations: boolean
    setRoute: (id: string) => void
    openConversations: () => void
  } | null,
}))
vi.mock("@/contexts/workbench-route-context", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/contexts/workbench-route-context")
  >()),
  useOptionalWorkbenchRoute: () => nav.route,
}))

import fragment from "@/i18n/extensions/FR.json"
import {
  createMockTransport,
  type MockTransport,
  type MockTransportMode,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  FrameDocument,
  PanelContext,
  PanelPlacement,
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
  MIN_FRAME_HEIGHT,
  PANEL_MAX_HEIGHT,
} from "@/components/extensions/frame/bridge"
import {
  ExtensionFramePanel,
  FRAME_HELLO_TIMEOUT_MS,
  watchesFrameStart,
} from "@/components/extensions/frame"
import { FRAME_THEME_SETTLE_MS } from "@/components/extensions/frame/frame-context"
import {
  postFrameLaunch,
  resetFrameLaunches,
  takeFrameLaunch,
} from "@/components/extensions/frame/launch"
import { MountFrameCallsProvider } from "@/components/extensions/mounts/frame-calls"
import { useExtensionPanelContext } from "@/components/extensions/panel-context"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import {
  resetTabStore,
  useTabStore,
  type TabItemInternal,
} from "@/stores/tab-store"
import { clearTasksFocus, peekTasksFocus } from "@/lib/workbench-focus"

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const boardView: PanelView = {
  key: "ext:acme.jira:board",
  panel: {
    id: "board",
    title: { en: "Board" },
    placements: ["workspace", "page"],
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
  panels: [boardView],
  statusBar: [],
  navBadges: [],
}

const DOC: FrameDocument = {
  frameId: "f-1",
  instance: "acme.jira",
  panel: "board",
  activation: "a1",
  html:
    '<!doctype html><html><head><meta http-equiv="Content-Security-Policy" ' +
    "content=\"default-src 'none'\"></head><body>board</body></html>",
  credential: "c0ffee",
  methods: ["conversations/list", "storage/get"],
}

const PANEL_CONTEXT: PanelContext = { folderId: "3", conversationId: "12" }

/** The window methods, as `frame/ready` lists them after the others. */
const WINDOW_METHODS = [
  "ui/openUrl",
  "ui/open",
  "ui/launchPanel",
  "ui/setPageAction",
]

type Locale = keyof typeof fragment

/**
 * The host's end of a `MessageChannel`, by hand: records what the host
 * posts and lets the test speak as the frame.
 */
class FakePort {
  sent: Record<string, unknown>[] = []
  started = false
  closed = false
  private readonly listeners = new Set<(event: { data: unknown }) => void>()

  postMessage(message: Record<string, unknown>) {
    if (this.closed) throw new Error("the port is closed")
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

  start() {
    this.started = true
  }

  close() {
    this.closed = true
  }

  /** The frame sends `message` on its end. */
  receive(message: unknown) {
    for (const listener of [...this.listeners]) listener({ data: message })
  }

  /** The notifications the host sent, by method. */
  notifications(method: string) {
    return this.sent.filter((message) => message.method === method)
  }
}

function Panel({
  locale = "en",
  placement = "page",
  launchTarget = true,
  hidden = false,
}: {
  locale?: Locale
  placement?: PanelPlacement
  launchTarget?: boolean
  /** Kept mounted but hidden (`OverlayHostHiddenProvider`). */
  hidden?: boolean
}) {
  return (
    <NextIntlClientProvider
      locale={locale}
      messages={{ extensions: { FR: fragment[locale] } }}
    >
      <OverlayHostHiddenProvider hidden={hidden}>
        <ExtensionFramePanel
          view={boardView}
          extension={jira}
          placement={placement}
          context={PANEL_CONTEXT}
          launchTarget={launchTarget}
        />
      </OverlayHostHiddenProvider>
    </NextIntlClientProvider>
  )
}

function hello(credential = DOC.credential, version = 1) {
  return { type: "codeg-frame-hello", version, credential }
}

/** A `message` event on the main window, as `postMessage` delivers it. */
function postToWindow(source: unknown, data: unknown, port: FakePort | null) {
  const event = new Event("message")
  Object.defineProperties(event, {
    data: { value: data },
    source: { value: source },
    ports: { value: port ? [port] : [] },
    origin: { value: "null" },
  })
  act(() => {
    window.dispatchEvent(event)
  })
}

function frameElement(): HTMLIFrameElement {
  return screen.getByTitle("Board") as HTMLIFrameElement
}

/** The frame posts its hello with a new port; returns the port. */
function connect(port = new FakePort()): FakePort {
  postToWindow(frameElement().contentWindow, hello(), port)
  return port
}

/** The `onClick` React has on `element` now: what a click landing on it
 *  before React draws it again runs. */
function reactOnClick(element: Element): () => void {
  const key = Object.keys(element).find((name) =>
    name.startsWith("__reactProps$")
  )
  if (!key) throw new Error("not a React element")
  return (element as unknown as Record<string, { onClick: () => void }>)[key]
    .onClick
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve()
  })
}

function setActivation(activation: string) {
  act(() => {
    useExtensionsStore.setState({
      extensions: new Map([["acme.jira", { ...jira, activation }]]),
    })
  })
}

let backend: MockTransport

/** The desktop's resource listener, as `extensions_frame_resource_base`
 *  answers it. */
const LOOPBACK = "http://127.0.0.1:4555"

/** The resource base each kind of window passes (P7b). */
const RESOURCE_BASE: Record<MockTransportMode, string> = {
  tauri: `${LOOPBACK}/frame/`,
  remote: `${LOOPBACK}/remote/1/`,
  // The mock's `getServerBaseUrl()`.
  web: "http://127.0.0.1:3080/api/extensions/frame/",
}

function installBackend(mode: MockTransportMode = "tauri") {
  backend = createMockTransport({ mode })
  backend.answer("extensions_frame_open", DOC)
  backend.answer("extensions_frame_close", null)
  backend.answer(
    "extensions_frame_resource_base",
    (args: Record<string, unknown>) =>
      args.connectionId === null
        ? `${LOOPBACK}/frame/`
        : `${LOOPBACK}/remote/${String(args.connectionId)}/`
  )
  // The sites always allowed for `ui/openUrl`, kept as the host keeps them.
  backend.answer("extensions_open_url_origins", () => [...allowedSites])
  backend.answer(
    "extensions_set_open_url_origin",
    (args: Record<string, unknown>) => {
      const origin = String(args.origin)
      if (args.allowed) allowedSites.add(origin)
      else allowedSites.delete(origin)
      return [...allowedSites]
    }
  )
  return backend
}

const allowedSites = new Set<string>()

beforeEach(() => {
  platform.name = "macos"
  allowedSites.clear()
  nav.route = null
  links.browser.mockClear()
  links.os.mockClear()
  installBackend()
  useExtensionsStore.setState({
    extensions: new Map([["acme.jira", jira]]),
  })
  useAppWorkspaceStore.setState({
    allFolders: [{ id: 3, name: "codeg", path: "/work/codeg" }],
    conversations: [{ id: 12, folder_id: 3, title: "Fix login" }],
  } as never)
  document.documentElement.classList.remove("dark")
  document.documentElement.style.setProperty("--background", "oklch(1 0 0)")
})

afterEach(() => {
  resetExtensionsStore()
  resetAppWorkspaceStore()
  resetFrameLaunches()
  clearTasksFocus(peekTasksFocus())
  document.documentElement.classList.remove("dark")
  document.documentElement.removeAttribute("style")
})

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("iframe panel", () => {
  it("loads the panel document with srcdoc in a sandbox without same-origin", async () => {
    render(<Panel />)
    const iframe = (await screen.findByTitle("Board")) as HTMLIFrameElement

    expect(backend.callsTo("extensions_frame_open").map((c) => c.args)).toEqual(
      [{ key: "ext:acme.jira:board", resourceBase: RESOURCE_BASE.tauri }]
    )
    expect(iframe.getAttribute("srcdoc")).toBe(DOC.html)
    expect(iframe.hasAttribute("src")).toBe(false)
    expect(iframe.getAttribute("sandbox")).toBe("allow-scripts allow-forms")
    // Copying from the frame is up to the browser, on the user's gesture.
    expect(iframe.getAttribute("allow")).toBe("clipboard-write")
    const tokens = (iframe.getAttribute("sandbox") ?? "").split(/\s+/)
    expect(tokens).not.toContain("allow-same-origin")
    expect(tokens).not.toContain("allow-top-navigation")
    expect(tokens).not.toContain("allow-popups")
  })

  it("accepts the port only with the bootstrap credential, once", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const frameWindow = frameElement().contentWindow

    const wrongCredential = new FakePort()
    postToWindow(frameWindow, hello("not-it"), wrongCredential)
    const wrongVersion = new FakePort()
    postToWindow(frameWindow, hello(DOC.credential, 2), wrongVersion)
    const noPort = hello()
    postToWindow(frameWindow, noPort, null)
    expect(wrongCredential.sent).toEqual([])
    expect(wrongVersion.sent).toEqual([])

    const port = connect()
    expect(port.started).toBe(true)
    expect(port.notifications("frame/ready")).toHaveLength(1)

    // The credential works once: a second hello gets nothing.
    const again = new FakePort()
    postToWindow(frameWindow, hello(), again)
    expect(again.sent).toEqual([])
    expect(port.notifications("frame/ready")).toHaveLength(1)
  })

  it("ignores a hello from another window", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const other = document.createElement("iframe")
    document.body.appendChild(other)

    const fromParent = new FakePort()
    postToWindow(window, hello(), fromParent)
    const fromOther = new FakePort()
    postToWindow(other.contentWindow, hello(), fromOther)
    const fromNowhere = new FakePort()
    postToWindow(null, hello(), fromNowhere)
    expect(fromParent.sent).toEqual([])
    expect(fromOther.sent).toEqual([])
    expect(fromNowhere.sent).toEqual([])

    // The credential was not used up by them.
    const port = connect()
    expect(port.notifications("frame/ready")).toHaveLength(1)
    other.remove()
  })

  it("sends frame/ready with the methods and the context", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()

    expect(port.sent).toHaveLength(1)
    expect(port.sent[0]).toEqual({
      jsonrpc: "2.0",
      method: "frame/ready",
      params: {
        api: { major: 1, minor: 4 },
        instance: "acme.jira",
        panel: "board",
        frameId: "f-1",
        methods: ["conversations/list", "storage/get", ...WINDOW_METHODS],
        context: {
          theme: {
            mode: "light",
            variables: expect.objectContaining({
              "--background": "oklch(1 0 0)",
            }),
          },
          locale: "en",
          workspace: { folderId: "3", name: "codeg", path: "/work/codeg" },
          conversation: { conversationId: "12", title: "Fix login" },
        },
      },
    })
  })

  it("forwards a frame request as extensions_frame_call", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()

    backend.answerOnce("extensions_frame_call", {
      kind: "ok",
      value: { moved: true },
    })
    port.receive({
      jsonrpc: "2.0",
      id: 1,
      method: "frame/request",
      params: { name: "moveIssue", input: { key: "PROJ-1" } },
    })
    await waitFor(() =>
      expect(port.sent).toContainEqual({
        jsonrpc: "2.0",
        id: 1,
        result: { moved: true },
      })
    )
    expect(backend.lastCall("extensions_frame_call")?.args).toEqual({
      frameId: "f-1",
      method: "frame/request",
      params: { name: "moveIssue", input: { key: "PROJ-1" } },
      context: { folderId: "3", conversationId: "12" },
    })

    // The extension's error and a failed command both become JSON-RPC errors.
    backend.answerOnce("extensions_frame_call", {
      kind: "error",
      error: { code: -32001, message: "needs conversations:write" },
    })
    port.receive({
      jsonrpc: "2.0",
      id: 2,
      method: "conversations/create",
      params: { folderId: "3", agent: "claude_code" },
    })
    await waitFor(() =>
      expect(port.sent).toContainEqual({
        jsonrpc: "2.0",
        id: 2,
        error: { code: -32001, message: "needs conversations:write" },
      })
    )
    backend.failOnce("extensions_frame_call", "the backend went away")
    port.receive({ jsonrpc: "2.0", id: "3", method: "storage/get", params: {} })
    await waitFor(() =>
      expect(
        port.sent.find((message) => message.id === "3")?.error
      ).toMatchObject({ code: -32004 })
    )
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(3)
  })

  it("pushes theme and locale changes over the port without rebuilding", async () => {
    const { rerender } = render(<Panel />)
    const iframe = await screen.findByTitle("Board")
    const port = connect()

    await act(async () => {
      document.documentElement.classList.add("dark")
      await Promise.resolve()
    })
    await waitFor(() =>
      expect(port.notifications("frame/context")).toHaveLength(1)
    )
    expect(port.notifications("frame/context")[0].params).toMatchObject({
      theme: { mode: "dark" },
      locale: "en",
    })

    rerender(<Panel locale="zh-CN" />)
    await waitFor(() =>
      expect(port.notifications("frame/context")).toHaveLength(2)
    )
    expect(port.notifications("frame/context")[1].params).toMatchObject({
      theme: { mode: "dark" },
      locale: "zh-CN",
    })

    // Same iframe, same document, one open.
    expect(screen.getByTitle("Board")).toBe(iframe)
    expect(iframe.getAttribute("srcdoc")).toBe(DOC.html)
    expect(backend.callsTo("extensions_frame_open")).toHaveLength(1)
    expect(port.notifications("frame/ready")).toHaveLength(1)
  })

  it("clamps the requested height", async () => {
    const { rerender } = render(<Panel placement="page" />)
    await screen.findByTitle("Board")
    const port = connect()
    const resize = (height: unknown) =>
      act(() => {
        port.receive({
          jsonrpc: "2.0",
          method: "frame/resize",
          params: { height },
        })
      })

    resize(640.2)
    expect(frameElement().style.height).toBe("641px")
    resize(99_999)
    expect(frameElement().style.height).toBe(`${PANEL_MAX_HEIGHT.page}px`)
    resize(3)
    expect(frameElement().style.height).toBe(`${MIN_FRAME_HEIGHT}px`)
    resize("tall")
    expect(frameElement().style.height).toBe(`${MIN_FRAME_HEIGHT}px`)

    resize(99_999)
    rerender(<Panel placement="workspace" />)
    expect(frameElement().style.height).toBe(`${PANEL_MAX_HEIGHT.workspace}px`)
  })

  it("revokes the port when the activation changes", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()

    setActivation("a2")

    expect(port.sent[port.sent.length - 1]).toEqual({
      jsonrpc: "2.0",
      method: "frame/revoked",
      params: { reason: "deactivated" },
    })
    expect(port.closed).toBe(true)
    expect(screen.queryByTitle("Board")).toBeNull()
    expect(screen.getByText(fragment.en.revoked)).toBeInTheDocument()

    // Nothing the frame sends is forwarded any more.
    port.receive({ jsonrpc: "2.0", id: 9, method: "storage/get", params: {} })
    await flush()
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(0)
  })

  it("drops a call answer that arrives after the port was revoked", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()
    const answer = backend.defer("extensions_frame_call")

    port.receive({
      jsonrpc: "2.0",
      id: 7,
      method: "conversations/list",
      params: {},
    })
    await waitFor(() => expect(answer.called).toBe(true))

    setActivation("a2")
    const sentBefore = port.sent.length
    answer.resolve({ kind: "ok", value: { conversations: [] } })
    await flush()

    expect(port.sent).toHaveLength(sentBefore)
    expect(port.sent.some((message) => message.id === 7)).toBe(false)
  })

  it("closes the frame registration on unmount", async () => {
    const { unmount } = render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()

    unmount()
    await flush()

    expect(
      backend.callsTo("extensions_frame_close").map((c) => c.args)
    ).toEqual([{ frameId: "f-1" }])
    expect(port.sent[port.sent.length - 1]).toEqual({
      jsonrpc: "2.0",
      method: "frame/revoked",
      params: { reason: "closed" },
    })
    expect(port.closed).toBe(true)

    // A document that arrives after the panel is gone is closed at once.
    const late = backend.defer("extensions_frame_open")
    const second = render(<Panel />)
    // The open goes out once the resource base is known.
    await waitFor(() => expect(late.called).toBe(true))
    second.unmount()
    late.resolve({ ...DOC, frameId: "f-2" })
    await flush()
    expect(
      backend.callsTo("extensions_frame_close").map((c) => c.args)
    ).toEqual([{ frameId: "f-1" }, { frameId: "f-2" }])
  })

  it("shows open-in-browser instead on a Windows desktop window of a remote workspace", async () => {
    platform.name = "windows"
    installBackend("remote")
    const remote = render(<Panel />)

    expect(
      screen.getByText(fragment.en.openInBrowser.title)
    ).toBeInTheDocument()
    expect(screen.queryByTitle("Board")).toBeNull()
    await flush()
    expect(backend.callsTo("extensions_frame_open")).toHaveLength(0)
    remote.unmount()

    // A local Windows desktop window shows the panel.
    installBackend("tauri")
    render(<Panel />)
    expect(await screen.findByTitle("Board")).toBeInTheDocument()
    expect(screen.queryByText(fragment.en.openInBrowser.title)).toBeNull()
  })

  it("loads the same way over a web bearer transport and a remote desktop transport", async () => {
    for (const mode of ["web", "remote"] as const) {
      installBackend(mode)
      // A browser on Windows is not the desktop window case.
      platform.name = mode === "web" ? "windows" : "macos"
      const view = render(<Panel />)
      const iframe = (await screen.findByTitle("Board")) as HTMLIFrameElement

      expect(
        backend.callsTo("extensions_frame_open").map((c) => c.args)
      ).toEqual([
        { key: "ext:acme.jira:board", resourceBase: RESOURCE_BASE[mode] },
      ])
      expect(iframe.getAttribute("srcdoc")).toBe(DOC.html)
      expect(iframe.getAttribute("sandbox")).toBe("allow-scripts allow-forms")

      const port = connect()
      expect(port.notifications("frame/ready")).toHaveLength(1)
      backend.answerOnce("extensions_frame_call", { kind: "ok", value: 1 })
      port.receive({
        jsonrpc: "2.0",
        id: 1,
        method: "frame/request",
        params: { name: "ping" },
      })
      await waitFor(() =>
        expect(port.sent).toContainEqual({ jsonrpc: "2.0", id: 1, result: 1 })
      )

      view.unmount()
      await flush()
      expect(
        backend.callsTo("extensions_frame_close").map((c) => c.args)
      ).toEqual([{ frameId: "f-1" }])
    }
  })

  it("passes this window's resource base to extensions_frame_open", async () => {
    for (const mode of ["tauri", "remote", "web"] as const) {
      installBackend(mode)
      const view = render(<Panel />)
      await screen.findByTitle("Board")

      expect(
        backend.callsTo("extensions_frame_open").map((c) => c.args)
      ).toEqual([
        { key: "ext:acme.jira:board", resourceBase: RESOURCE_BASE[mode] },
      ])
      // A desktop window asks its own desktop (with the remote connection,
      // if any); a browser uses its server's route and asks no one.
      expect(
        backend.callsTo("extensions_frame_resource_base").map((c) => c.args)
      ).toEqual(
        mode === "web" ? [] : [{ connectionId: mode === "remote" ? 1 : null }]
      )

      view.unmount()
      await flush()
    }
  })

  it("opens without a resource base when the desktop cannot serve resources", async () => {
    backend.fail("extensions_frame_resource_base", "cannot listen on 127.0.0.1")
    render(<Panel />)
    const iframe = (await screen.findByTitle("Board")) as HTMLIFrameElement

    expect(backend.callsTo("extensions_frame_open").map((c) => c.args)).toEqual(
      [{ key: "ext:acme.jira:board" }]
    )
    expect(iframe.getAttribute("srcdoc")).toBe(DOC.html)
    expect(screen.queryByText(fragment.en.loadFailed)).toBeNull()

    // The port works the same.
    const port = connect()
    expect(port.notifications("frame/ready")).toHaveLength(1)
  })
})

describe("iframe panel that does not start", () => {
  const stalled = fragment.en.stalled
  const proxyHint = stalled.proxyHint.replace(
    "{path}",
    "/api/extensions/frame/*"
  )
  /** A document whose script is a file of its own (P7b). */
  const SCRIPTED: FrameDocument = {
    ...DOC,
    html:
      '<!doctype html><html><head><script type="module" src="./app.js">' +
      "</script></head><body>board</body></html>",
  }

  afterEach(() => {
    vi.useRealTimers()
  })

  /** Renders the panel under fake timers and waits for its iframe. */
  async function renderStarted(
    mode: MockTransportMode,
    opened: FrameDocument = SCRIPTED
  ) {
    installBackend(mode)
    backend.answer("extensions_frame_open", opened)
    vi.useFakeTimers()
    render(<Panel />)
    for (let i = 0; i < 5 && screen.queryByTitle("Board") === null; i += 1) {
      await flush()
    }
    expect(screen.getByTitle("Board")).toBeInTheDocument()
  }

  async function advance(ms: number) {
    await act(async () => {
      vi.advanceTimersByTime(ms)
    })
  }

  it("says the panel did not start, and that a proxy may block its files, when no hello comes in time", async () => {
    await renderStarted("web")

    await advance(FRAME_HELLO_TIMEOUT_MS - 1)
    expect(screen.queryByText(stalled.title)).toBeNull()
    await advance(1)

    expect(screen.getByText(stalled.title)).toBeInTheDocument()
    expect(
      screen.getByText(
        stalled.description.replace(
          "{seconds}",
          String(FRAME_HELLO_TIMEOUT_MS / 1000)
        )
      )
    ).toBeInTheDocument()
    expect(screen.getByText(proxyHint)).toBeInTheDocument()
    // The iframe stays: a late hello still connects, and clears the notice.
    const port = connect()
    expect(port.notifications("frame/ready")).toHaveLength(1)
    expect(screen.queryByText(stalled.title)).toBeNull()
  })

  it("reopens the panel from the notice", async () => {
    await renderStarted("web")
    await advance(FRAME_HELLO_TIMEOUT_MS)
    expect(screen.getByText(stalled.title)).toBeInTheDocument()

    act(() => {
      screen.getByRole("button", { name: fragment.en.retry }).click()
    })
    for (let i = 0; i < 5; i += 1) await flush()
    expect(backend.callsTo("extensions_frame_open")).toHaveLength(2)
    expect(screen.queryByText(stalled.title)).toBeNull()
  })

  it("does not flag a page without scripts, a desktop window, or a frame that said hello", async () => {
    // A page without scripts: it cannot connect, and needs no note.
    await renderStarted("web", DOC)
    await advance(FRAME_HELLO_TIMEOUT_MS * 2)
    expect(screen.queryByText(stalled.title)).toBeNull()
    cleanup()
    vi.useRealTimers()

    // A desktop window: its resources do not go through a sign-in proxy.
    await renderStarted("tauri")
    await advance(FRAME_HELLO_TIMEOUT_MS * 2)
    expect(screen.queryByText(stalled.title)).toBeNull()
    cleanup()
    vi.useRealTimers()

    await renderStarted("web")
    connect()
    await advance(FRAME_HELLO_TIMEOUT_MS * 2)
    expect(screen.queryByText(stalled.title)).toBeNull()
  })

  it("watches browser documents with a resource base and scripts of their own", () => {
    const base = "http://127.0.0.1:3080/api/extensions/frame/"
    // The E2E-C timeline card: an inline module importing the bridge from a
    // file of its own (the import a sign-in proxy refused).
    const card =
      '<!doctype html><html><head><script type="application/json" ' +
      'id="codeg-frame-bootstrap">{}</script></head><body>' +
      '<div id="card">frame card loading…</div><script type="module">' +
      'import { connect } from "../sdk/frame/index.js"</script></body></html>'
    expect(watchesFrameStart(card, base, false)).toBe(true)
    expect(watchesFrameStart(SCRIPTED.html, base, false)).toBe(true)
    expect(watchesFrameStart("<script>connect()</script>", base, false)).toBe(
      true
    )
    // No resource base, a desktop window, or nothing but data blocks (the
    // injected bootstrap): never.
    expect(watchesFrameStart(card, null, false)).toBe(false)
    expect(watchesFrameStart(card, base, true)).toBe(false)
    expect(
      watchesFrameStart(
        '<script type="application/json" id="codeg-frame-bootstrap">{}</script>',
        base,
        false
      )
    ).toBe(false)
    expect(watchesFrameStart(DOC.html, base, false)).toBe(false)
  })
})

describe("iframe panel theme pushes", () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  it("pushes one frame/context per light and dark switch, once the theme settled", async () => {
    vi.useFakeTimers()
    render(<Panel />)
    for (let i = 0; i < 5 && screen.queryByTitle("Board") === null; i += 1) {
      await flush()
    }
    const port = connect()

    // A switch to dark comes in two steps a few ms apart: the class, then
    // the theme's inline tokens for the new mode.
    await act(async () => {
      document.documentElement.classList.add("dark")
      await Promise.resolve()
    })
    await act(async () => {
      vi.advanceTimersByTime(3)
    })
    await act(async () => {
      document.documentElement.style.setProperty("--background", "oklch(0 0 0)")
      await Promise.resolve()
    })
    expect(port.notifications("frame/context")).toHaveLength(0)

    await act(async () => {
      vi.advanceTimersByTime(FRAME_THEME_SETTLE_MS)
    })
    const pushes = port.notifications("frame/context")
    expect(pushes).toHaveLength(1)
    expect(pushes[0].params).toMatchObject({
      theme: { mode: "dark", variables: { "--background": "oklch(0 0 0)" } },
    })
  })
})

describe("iframe panel mount calls", () => {
  it("forwards every call to the backend, as before, without a mount point's answers", async () => {
    render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()

    // `frame/ready` lists the document's methods (and the window's own).
    expect(
      (port.notifications("frame/ready")[0].params as { methods: string[] })
        .methods
    ).toEqual([...DOC.methods, ...WINDOW_METHODS])

    // A mount call goes to the backend like any other (which refuses it).
    backend.answerOnce("extensions_frame_call", {
      kind: "error",
      error: { code: -32601, message: "fileViewer/read is not a frame method" },
    })
    port.receive({
      jsonrpc: "2.0",
      id: 1,
      method: "fileViewer/read",
      params: {},
    })
    await waitFor(() =>
      expect(port.sent).toContainEqual({
        jsonrpc: "2.0",
        id: 1,
        error: {
          code: -32601,
          message: "fileViewer/read is not a frame method",
        },
      })
    )
    expect(backend.lastCall("extensions_frame_call")?.args).toEqual({
      frameId: "f-1",
      method: "fileViewer/read",
      params: {},
      context: { folderId: "3", conversationId: "12" },
    })
  })

  it("answers mount calls in the window when the mount point gives answers", async () => {
    const handler = vi.fn(async (method: string, params: unknown) => {
      if (method === "fileViewer/write") {
        throw { code: -32003, message: "stale" }
      }
      return { method, params }
    })
    render(
      <NextIntlClientProvider
        locale="en"
        messages={{ extensions: { FR: fragment.en } }}
      >
        <MountFrameCallsProvider handler={handler}>
          <ExtensionFramePanel
            view={boardView}
            extension={jira}
            placement="page"
            context={PANEL_CONTEXT}
          />
        </MountFrameCallsProvider>
      </NextIntlClientProvider>
    )
    await screen.findByTitle("Board")
    const port = connect()

    expect(
      (port.notifications("frame/ready")[0].params as { methods: string[] })
        .methods
    ).toEqual([
      ...DOC.methods,
      "fileViewer/read",
      "fileViewer/write",
      "timelineItem/read",
      ...WINDOW_METHODS,
    ])

    port.receive({
      jsonrpc: "2.0",
      id: 1,
      method: "fileViewer/read",
      params: {},
    })
    await waitFor(() =>
      expect(port.sent).toContainEqual({
        jsonrpc: "2.0",
        id: 1,
        result: { method: "fileViewer/read", params: {} },
      })
    )
    port.receive({
      jsonrpc: "2.0",
      id: 2,
      method: "fileViewer/write",
      params: { content: "x", baseRevision: 1 },
    })
    await waitFor(() =>
      expect(port.sent).toContainEqual({
        jsonrpc: "2.0",
        id: 2,
        error: { code: -32003, message: "stale" },
      })
    )
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(0)

    // Everything else still goes to the backend.
    backend.answerOnce("extensions_frame_call", { kind: "ok", value: 1 })
    port.receive({ jsonrpc: "2.0", id: 3, method: "storage/get", params: {} })
    await waitFor(() =>
      expect(port.sent).toContainEqual({ jsonrpc: "2.0", id: 3, result: 1 })
    )
    expect(handler).toHaveBeenCalledTimes(2)

    // After the activation moved on, a late mount answer is dropped too.
    setActivation("a2")
    const sentBefore = port.sent.length
    port.receive({ jsonrpc: "2.0", id: 4, method: "fileViewer/read" })
    await flush()
    expect(port.sent).toHaveLength(sentBefore)
  })

  it("never calls the mount point's handler for a frame whose activation moved on", async () => {
    const handler = vi.fn(async () => ({ revision: 2 }))
    render(
      <NextIntlClientProvider
        locale="en"
        messages={{ extensions: { FR: fragment.en } }}
      >
        <MountFrameCallsProvider handler={handler}>
          <ExtensionFramePanel
            view={boardView}
            extension={jira}
            placement="page"
            context={PANEL_CONTEXT}
          />
        </MountFrameCallsProvider>
      </NextIntlClientProvider>
    )
    await screen.findByTitle("Board")
    const port = connect()

    // The store moved on, and the call arrives before the panel re-rendered
    // (so before its effect revoked the port).
    useExtensionsStore.setState({
      extensions: new Map([["acme.jira", { ...jira, activation: "a2" }]]),
    })
    port.receive({
      jsonrpc: "2.0",
      id: 1,
      method: "fileViewer/write",
      params: { content: "x", baseRevision: 1, save: true },
    })
    await flush()

    expect(handler).not.toHaveBeenCalled()
    expect(port.sent.some((message) => message.id === 1)).toBe(false)
    expect(port.notifications("frame/revoked")).toHaveLength(1)
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(0)
  })
})

describe("iframe panel window calls", () => {
  const JIRA_URL = "https://acme.atlassian.net/browse/WEB-142"
  const JIRA_SITE = "https://acme.atlassian.net"
  const m = fragment.en.openUrl

  /** The frame calls window method `method`. */
  function windowCall(
    port: FakePort,
    id: number,
    method: string,
    params: unknown
  ) {
    port.receive({ jsonrpc: "2.0", id, method, params })
  }

  /** The answer the frame got to call `id`. */
  function answerTo(port: FakePort, id: number) {
    return port.sent.find((message) => message.id === id)
  }

  async function connected(): Promise<FakePort> {
    render(<Panel />)
    await screen.findByTitle("Board")
    return connect()
  }

  function withRoute() {
    const route = {
      routeId: "conversations",
      isConversations: true,
      setRoute: vi.fn(),
      openConversations: vi.fn(),
    }
    nav.route = route
    return route
  }

  it("asks before opening a web address, and opens it only on Open", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: JIRA_URL })

    const dialog = await screen.findByRole("alertdialog")
    expect(dialog.textContent).toContain(m.title)
    expect(dialog.textContent).toContain(
      m.description.replace("{name}", "Jira")
    )
    expect(dialog.textContent).toContain(JIRA_URL)
    expect(dialog.textContent).toContain(
      m.always.replace("{origin}", JIRA_SITE)
    )
    await flush()
    expect(links.browser).not.toHaveBeenCalled()
    expect(answerTo(port, 1)).toBeUndefined()

    fireEvent.click(screen.getByRole("button", { name: m.open }))
    await waitFor(() =>
      expect(answerTo(port, 1)).toEqual({
        jsonrpc: "2.0",
        id: 1,
        result: { opened: true },
      })
    )
    expect(links.browser).toHaveBeenCalledWith(JIRA_URL)
    expect(links.os).not.toHaveBeenCalled()
    // Not ticked: nothing is remembered.
    expect(backend.callsTo("extensions_set_open_url_origin")).toHaveLength(0)
    expect(screen.queryByRole("alertdialog")).toBeNull()
  })

  it("draws the question closed, unanswered, while the panel is hidden", async () => {
    const { rerender } = render(<Panel />)
    await screen.findByTitle("Board")
    const port = connect()
    windowCall(port, 1, "ui/openUrl", { url: JIRA_URL })
    await screen.findByRole("alertdialog")

    // Kept mounted behind another page: no dialog over it, no answer.
    rerender(<Panel hidden />)
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    await flush()
    expect(answerTo(port, 1)).toBeUndefined()

    // Shown again: the same question, still open.
    rerender(<Panel />)
    expect(await screen.findByRole("alertdialog")).toHaveTextContent(JIRA_URL)
    fireEvent.click(screen.getByRole("button", { name: m.open }))
    await waitFor(() =>
      expect(answerTo(port, 1)).toEqual({
        jsonrpc: "2.0",
        id: 1,
        result: { opened: true },
      })
    )
  })

  it("answers opened: false on Cancel", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: JIRA_URL })
    await screen.findByRole("alertdialog")

    fireEvent.click(screen.getByRole("button", { name: m.cancel }))
    await waitFor(() =>
      expect(answerTo(port, 1)).toEqual({
        jsonrpc: "2.0",
        id: 1,
        result: { opened: false },
      })
    )
    expect(links.browser).not.toHaveBeenCalled()
  })

  it("opens an always-allowed site at once, and still asks for another", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: JIRA_URL })
    await screen.findByRole("alertdialog")
    fireEvent.click(screen.getByRole("checkbox"))
    fireEvent.click(screen.getByRole("button", { name: m.open }))
    await waitFor(() =>
      expect(answerTo(port, 1)).toMatchObject({ result: { opened: true } })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_set_open_url_origin")?.args).toEqual({
        instance: "acme.jira",
        origin: JIRA_SITE,
        allowed: true,
      })
    )

    // The same site: no question.
    windowCall(port, 2, "ui/openUrl", {
      url: `${JIRA_SITE}/browse/WEB-7`,
    })
    await waitFor(() =>
      expect(answerTo(port, 2)).toMatchObject({ result: { opened: true } })
    )
    expect(links.browser).toHaveBeenLastCalledWith(`${JIRA_SITE}/browse/WEB-7`)
    expect(screen.queryByRole("alertdialog")).toBeNull()

    // Another site (another port is another site, too): asked again.
    windowCall(port, 3, "ui/openUrl", {
      url: "https://acme.atlassian.net:8443/",
    })
    await screen.findByRole("alertdialog")
    expect(answerTo(port, 3)).toBeUndefined()
    expect(links.browser).toHaveBeenCalledTimes(2)
  })

  it("asks every time for mailto and tel, without always-allow, and hands them to the system", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: "mailto:dev@acme.test" })
    await screen.findByRole("alertdialog")
    expect(screen.queryByRole("checkbox")).toBeNull()
    // Nothing to look up for them.
    expect(backend.callsTo("extensions_open_url_origins")).toHaveLength(0)

    fireEvent.click(screen.getByRole("button", { name: m.open }))
    await waitFor(() =>
      expect(answerTo(port, 1)).toMatchObject({ result: { opened: true } })
    )
    expect(links.os).toHaveBeenCalledWith("mailto:dev@acme.test")
    expect(links.browser).not.toHaveBeenCalled()

    windowCall(port, 2, "ui/openUrl", { url: "tel:+15550100" })
    await screen.findByRole("alertdialog")
    expect(screen.queryByRole("checkbox")).toBeNull()
  })

  it("keeps one question per frame: a newer one answers the older opened: false", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: "https://a.example/one" })
    await screen.findByRole("alertdialog")
    windowCall(port, 2, "ui/openUrl", { url: "https://b.example/two" })

    await waitFor(() =>
      expect(answerTo(port, 1)).toEqual({
        jsonrpc: "2.0",
        id: 1,
        result: { opened: false },
      })
    )
    const dialogs = screen.getAllByRole("alertdialog")
    expect(dialogs).toHaveLength(1)
    await waitFor(() =>
      expect(dialogs[0].textContent).toContain("https://b.example/two")
    )

    fireEvent.click(screen.getByRole("button", { name: m.open }))
    await waitFor(() =>
      expect(answerTo(port, 2)).toMatchObject({ result: { opened: true } })
    )
    expect(links.browser).toHaveBeenCalledTimes(1)
    expect(links.browser).toHaveBeenCalledWith("https://b.example/two")
  })

  it("answers only the question on screen: Open on one a newer question replaced opens nothing", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: "https://a.example/one" })
    await screen.findByRole("alertdialog")
    fireEvent.click(screen.getByRole("checkbox"))
    // The Open button as drawn for a.example's question, ticked: what a
    // click landing before the newer question is drawn runs.
    const staleOpen = reactOnClick(screen.getByRole("button", { name: m.open }))

    windowCall(port, 2, "ui/openUrl", { url: "https://b.example/two" })
    await waitFor(() =>
      expect(answerTo(port, 1)).toMatchObject({ result: { opened: false } })
    )
    await waitFor(() =>
      expect(screen.getByRole("alertdialog").textContent).toContain(
        "https://b.example/two"
      )
    )

    act(() => staleOpen())
    await flush()
    expect(links.browser).not.toHaveBeenCalled()
    expect(backend.callsTo("extensions_set_open_url_origin")).toHaveLength(0)
    expect(answerTo(port, 2)).toBeUndefined()
    // The question on screen still stands.
    expect(screen.getByRole("alertdialog").textContent).toContain(
      "https://b.example/two"
    )
  })

  it("opens nothing and asks nothing when the frame goes away while the allowed sites are read", async () => {
    const port = await connected()
    const allowedLookup = backend.defer("extensions_open_url_origins")
    const otherLookup = backend.defer("extensions_open_url_origins")
    windowCall(port, 1, "ui/openUrl", { url: JIRA_URL })
    windowCall(port, 2, "ui/openUrl", { url: "https://b.example/two" })
    await waitFor(() => expect(otherLookup.called).toBe(true))

    setActivation("a2")
    expect(port.notifications("frame/revoked")).toHaveLength(1)
    // An allowed site and another one, read back after the revocation.
    allowedLookup.resolve([JIRA_SITE])
    otherLookup.resolve([JIRA_SITE])
    await flush()
    expect(links.browser).not.toHaveBeenCalled()
    expect(screen.queryByRole("alertdialog")).toBeNull()
  })

  it("refuses other schemes and missing urls with invalidParams", async () => {
    const port = await connected()
    const urls = ["javascript:alert(1)", "file:///etc/passwd", "acme", 42]
    urls.forEach((url, index) =>
      windowCall(port, index + 1, "ui/openUrl", { url })
    )
    windowCall(port, 9, "ui/openUrl", null)

    for (const id of [1, 2, 3, 4, 9]) {
      await waitFor(() =>
        expect(answerTo(port, id)).toMatchObject({
          error: { code: -32602 },
        })
      )
    }
    expect(screen.queryByRole("alertdialog")).toBeNull()
    expect(links.browser).not.toHaveBeenCalled()
    expect(links.os).not.toHaveBeenCalled()
  })

  it("does nothing for a revoked frame, and closes its open question", async () => {
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: JIRA_URL })
    await screen.findByRole("alertdialog")

    setActivation("a2")
    expect(port.notifications("frame/revoked")).toHaveLength(1)
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    await flush()
    expect(answerTo(port, 1)).toBeUndefined()

    withRoute()
    const sentBefore = port.sent.length
    windowCall(port, 2, "ui/openUrl", { url: JIRA_URL })
    windowCall(port, 3, "ui/open", { kind: "task", id: "7" })
    windowCall(port, 4, "ui/launchPanel", { panel: "board" })
    await flush()
    expect(port.sent).toHaveLength(sentBefore)
    expect(screen.queryByRole("alertdialog")).toBeNull()
    expect(links.browser).not.toHaveBeenCalled()
    expect(backend.callsTo("work_task_get")).toHaveLength(0)
  })

  it("never sends a window method to the backend", async () => {
    withRoute()
    const port = await connected()
    windowCall(port, 1, "ui/openUrl", { url: "ftp://acme.test" })
    windowCall(port, 2, "ui/open", { kind: "nope", id: "1" })
    windowCall(port, 3, "ui/launchPanel", { panel: "nope" })
    for (const id of [1, 2, 3]) {
      await waitFor(() =>
        expect(answerTo(port, id)).toMatchObject({ error: expect.anything() })
      )
    }
    expect(backend.callsTo("extensions_frame_call")).toHaveLength(0)
  })

  it("shows a task on its project's board with ui/open", async () => {
    const route = withRoute()
    const port = await connected()
    backend.answer("work_task_get", { id: 7, folder_id: 3 })

    windowCall(port, 1, "ui/open", { kind: "task", id: "7" })
    await waitFor(() =>
      expect(answerTo(port, 1)).toEqual({ jsonrpc: "2.0", id: 1, result: {} })
    )
    expect(backend.lastCall("work_task_get")?.args).toEqual({ id: 7 })
    expect(peekTasksFocus()).toEqual({ folderId: 3, taskId: 7 })
    expect(route.setRoute).toHaveBeenCalledWith("tasks")
  })

  it("refuses ui/open with bad params, or where the window cannot show it", async () => {
    const port = await connected()
    // No workbench in this window.
    windowCall(port, 1, "ui/open", { kind: "task", id: "7" })
    await waitFor(() =>
      expect(answerTo(port, 1)).toMatchObject({ error: { code: -32004 } })
    )

    withRoute()
    windowCall(port, 2, "ui/open", { kind: "issue", id: "7" })
    windowCall(port, 3, "ui/open", { kind: "task", id: "seven" })
    windowCall(port, 4, "ui/open", "task")
    for (const id of [2, 3, 4]) {
      await waitFor(() =>
        expect(answerTo(port, id)).toMatchObject({ error: { code: -32602 } })
      )
    }
    expect(backend.callsTo("work_task_get")).toHaveLength(0)
  })

  describe("ui/launchPanel", () => {
    const reportView: PanelView = {
      key: "ext:acme.jira:report",
      panel: {
        id: "report",
        title: { en: "Report" },
        placements: ["page"],
        ui: "frame",
        entry: "ui/report.html",
      },
    }
    const otherView: PanelView = {
      key: "ext:acme.other:inbox",
      panel: {
        id: "inbox",
        title: { en: "Inbox" },
        placements: ["page"],
        ui: "frame",
        entry: "ui/inbox.html",
      },
    }

    beforeEach(() => {
      useExtensionsStore.setState({
        extensions: new Map([
          ["acme.jira", { ...jira, panels: [boardView, reportView] }],
          [
            "acme.other",
            { ...jira, instance: "acme.other", panels: [otherView] },
          ],
        ]),
      })
    })

    it("opens the extension's own panel and leaves the launch for it", async () => {
      const route = withRoute()
      const port = await connected()

      windowCall(port, 1, "ui/launchPanel", {
        panel: "report",
        launch: { issue: "WEB-142" },
      })
      await waitFor(() =>
        expect(answerTo(port, 1)).toEqual({ jsonrpc: "2.0", id: 1, result: {} })
      )
      expect(useExtensionsStore.getState().pageTarget).toBe(reportView.key)
      expect(route.setRoute).toHaveBeenCalledWith("extension")
      expect(takeFrameLaunch(reportView.key, "page")).toEqual({
        id: expect.any(String),
        data: { issue: "WEB-142" },
      })
    })

    it("opens no other extension's panel", async () => {
      const route = withRoute()
      const port = await connected()

      for (const [id, panel] of [
        [1, "inbox"],
        [2, "acme.other:inbox"],
        [3, otherView.key],
        [4, "missing"],
      ] as const) {
        windowCall(port, id, "ui/launchPanel", { panel, launch: { a: 1 } })
        await waitFor(() =>
          expect(answerTo(port, id)).toMatchObject({ error: { code: -32002 } })
        )
      }
      expect(route.setRoute).not.toHaveBeenCalled()
      expect(useExtensionsStore.getState().pageTarget).toBeNull()
      expect(takeFrameLaunch(otherView.key, "page")).toBeNull()
    })

    it("refuses a launch over 4 KB, a bad placement, and a placement the window lacks", async () => {
      const port = await connected()

      // No workbench: the page cannot open here; the launch is not left.
      windowCall(port, 1, "ui/launchPanel", { panel: "report", launch: 1 })
      await waitFor(() =>
        expect(answerTo(port, 1)).toMatchObject({ error: { code: -32004 } })
      )
      expect(takeFrameLaunch(reportView.key, "page")).toBeNull()

      const route = withRoute()
      windowCall(port, 2, "ui/launchPanel", {
        panel: "report",
        launch: { text: "x".repeat(4100) },
      })
      windowCall(port, 3, "ui/launchPanel", {
        panel: "report",
        placement: "sidebar",
      })
      windowCall(port, 4, "ui/launchPanel", {})
      for (const id of [2, 3, 4]) {
        await waitFor(() =>
          expect(answerTo(port, id)).toMatchObject({ error: { code: -32602 } })
        )
      }
      expect(route.setRoute).not.toHaveBeenCalled()
      expect(takeFrameLaunch(reportView.key, "page")).toBeNull()
    })

    it("gives a frame that connects after the launch the launch in frame/ready", async () => {
      const launch = postFrameLaunch(boardView.key, "page", { issue: "WEB-1" })
      const port = await connected()

      const ready = port.notifications("frame/ready")[0].params as {
        context: { launch?: unknown }
      }
      expect(ready.context.launch).toEqual(launch)
      await flush()
      // Taken once: no frame/context repeats it, nothing is left.
      expect(port.notifications("frame/context")).toHaveLength(0)
      expect(takeFrameLaunch(boardView.key, "page")).toBeNull()
    })

    it("gives a connected frame each launch in one frame/context, under a new id", async () => {
      withRoute()
      const port = await connected()

      windowCall(port, 1, "ui/launchPanel", {
        panel: "board",
        placement: "page",
        launch: { issue: "WEB-1" },
      })
      await waitFor(() =>
        expect(port.notifications("frame/context")).toHaveLength(1)
      )
      const first = (
        port.notifications("frame/context")[0].params as {
          launch: { id: string; data: unknown }
        }
      ).launch
      expect(first).toEqual({
        id: expect.any(String),
        data: { issue: "WEB-1" },
      })

      windowCall(port, 2, "ui/launchPanel", {
        panel: "board",
        placement: "page",
        launch: { issue: "WEB-1" },
      })
      await waitFor(() =>
        expect(port.notifications("frame/context")).toHaveLength(2)
      )
      const second = (
        port.notifications("frame/context")[1].params as {
          launch: { id: string; data: unknown }
        }
      ).launch
      expect(second.data).toEqual({ issue: "WEB-1" })
      expect(second.id).not.toBe(first.id)
      expect(takeFrameLaunch(boardView.key, "page")).toBeNull()
    })

    it("leaves a launch for the panel where it opens, not the same panel elsewhere", async () => {
      // The panel in the side panel, connected; the launch opens its page.
      withRoute()
      render(<Panel placement="workspace" />)
      await screen.findByTitle("Board")
      const port = connect()
      windowCall(port, 1, "ui/launchPanel", {
        panel: "board",
        placement: "page",
        launch: { issue: "WEB-1" },
      })
      await waitFor(() =>
        expect(answerTo(port, 1)).toEqual({ jsonrpc: "2.0", id: 1, result: {} })
      )
      await flush()
      expect(port.notifications("frame/context")).toHaveLength(0)
      expect(takeFrameLaunch(boardView.key, "workspace")).toBeNull()
      expect(takeFrameLaunch(boardView.key, "page")).toEqual({
        id: expect.any(String),
        data: { issue: "WEB-1" },
      })

      // The same panel and placement where launches do not open it (a
      // sidebar view, a file viewer): it takes none.
      cleanup()
      const launch = postFrameLaunch(boardView.key, "page", { issue: "WEB-2" })
      render(<Panel launchTarget={false} />)
      await screen.findByTitle("Board")
      const other = connect()
      const ready = other.notifications("frame/ready")[0].params as {
        context: { launch?: unknown }
      }
      expect(ready.context.launch).toBeUndefined()
      await flush()
      expect(other.notifications("frame/context")).toHaveLength(0)
      expect(takeFrameLaunch(boardView.key, "page")).toBe(launch)
    })

    it("delivers the launch as the JSON its size was measured on", async () => {
      withRoute()
      const port = await connected()

      // 8 KiB a port would carry as it is; as JSON, `{}`.
      windowCall(port, 1, "ui/launchPanel", {
        panel: "report",
        launch: { buf: new ArrayBuffer(8192), at: new Date(0) },
      })
      await waitFor(() =>
        expect(answerTo(port, 1)).toEqual({ jsonrpc: "2.0", id: 1, result: {} })
      )
      const launch = takeFrameLaunch(reportView.key, "page")
      expect(launch?.data).toEqual({ buf: {}, at: "1970-01-01T00:00:00.000Z" })
      expect((launch?.data as { buf: unknown }).buf).not.toBeInstanceOf(
        ArrayBuffer
      )
    })
  })
})

describe("the window's place", () => {
  function tab(
    id: string,
    folderId: number,
    conversationId: number
  ): TabItemInternal {
    return {
      id,
      kind: "conversation",
      folderId,
      conversationId,
      agentType: "claude_code",
      title: id,
      isPinned: false,
    }
  }

  const tabs = [tab("chat1", 7, 50), tab("chat2", 7, 51), tab("project", 3, 12)]

  /** The panel with the window's context, as the mount points give it. */
  function WindowPanel() {
    const context = useExtensionPanelContext()
    return (
      <NextIntlClientProvider
        locale="en"
        messages={{ extensions: { FR: fragment.en } }}
      >
        <ExtensionFramePanel
          view={boardView}
          extension={jira}
          placement="workspace"
          context={context}
        />
      </NextIntlClientProvider>
    )
  }

  /** A tab switch: the tab store, then (a commit later in the app) the
   *  active folder. */
  function activate(tabId: string) {
    act(() => {
      useTabStore.setState({ activeTabId: tabId })
    })
    act(() => {
      useTabStore.getState().syncActiveFolderId()
    })
  }

  beforeEach(() => {
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 3, name: "codeg", path: "/work/codeg", kind: "regular" },
        { id: 7, name: "Chat", path: "/chats/7", kind: "chat" },
      ],
      conversations: [
        { id: 12, folder_id: 3, title: "Fix login" },
        { id: 50, folder_id: 7, title: "Ask" },
        { id: 51, folder_id: 7, title: "Ask again" },
      ],
    } as never)
    useTabStore.setState({ rawTabs: tabs, tabs, activeTabId: "chat1" })
    useTabStore.getState().syncActiveFolderId()
  })

  afterEach(() => {
    resetTabStore()
  })

  it("gives no workspace in chat mode and one push per switch", async () => {
    render(<WindowPanel />)
    await screen.findByTitle("Board")
    const port = connect()

    const ready = port.notifications("frame/ready")[0].params as {
      context: Record<string, unknown>
    }
    expect(ready.context).not.toHaveProperty("workspace")
    expect(ready.context.conversation).toEqual({
      conversationId: "50",
      title: "Ask",
    })

    // Another chat conversation: followed, still without a workspace.
    activate("chat2")
    await flush()
    expect(port.notifications("frame/context")).toHaveLength(1)
    const chat = port.notifications("frame/context")[0].params as Record<
      string,
      unknown
    >
    expect(chat).not.toHaveProperty("workspace")
    expect(chat.conversation).toEqual({
      conversationId: "51",
      title: "Ask again",
    })

    // A project's tab: folder and conversation in one push.
    activate("project")
    await flush()
    expect(port.notifications("frame/context")).toHaveLength(2)
    expect(port.notifications("frame/context")[1].params).toMatchObject({
      workspace: { folderId: "3", name: "codeg", path: "/work/codeg" },
      conversation: { conversationId: "12", title: "Fix login" },
    })
  })
})
