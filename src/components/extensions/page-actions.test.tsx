import {
  act,
  cleanup,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({ toastError: vi.fn() }))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
const nav = vi.hoisted(() => ({ routeId: "extension" }))
vi.mock("@/contexts/workbench-route-context", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/contexts/workbench-route-context")
  >()),
  useOptionalWorkbenchRoute: () => ({
    routeId: nav.routeId,
    isConversations: nav.routeId === "conversations",
    setRoute: () => {},
    openConversations: () => {},
  }),
}))

import frameFragment from "@/i18n/extensions/FR.json"
import pageFragment from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  FrameDocument,
  PanelAction,
  PanelPlacement,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { ExtensionFramePanel } from "./frame"
import { resetPageFrames } from "./frame/page-actions"
import { SLOT_WIDTH } from "./mounts/workspace-actions"
import {
  ExtensionChromeActions,
  pageActionBadgeText,
  useExtensionPageActionsWidth,
} from "./page-actions"

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const KEY = "ext:acme.jira:board"

const ACTIONS: PanelAction[] = [
  { id: "refresh", title: { en: "Refresh" }, icon: "refresh-cw" },
  { id: "sync", title: { en: "Sync issues" }, icon: "cloud", command: "sync" },
]

function boardView(actions: PanelAction[] = ACTIONS): PanelView {
  return {
    key: KEY,
    panel: {
      id: "board",
      title: { en: "Board" },
      placements: ["workspace", "page"],
      ui: "frame",
      entry: "ui/board.html",
      actions,
    },
  }
}

function jira(
  view: PanelView = boardView(),
  activation = "a1"
): ExtensionContributions {
  return {
    instance: "acme.jira",
    activation,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: "Jira" },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [{ id: "sync", title: { en: "Sync issues" } }],
    panels: [view],
    statusBar: [],
    navBadges: [],
  }
}

let frameCount = 0

function doc(): FrameDocument {
  frameCount += 1
  return {
    frameId: `f-${frameCount}`,
    instance: "acme.jira",
    panel: "board",
    activation: "a1",
    html: "<!doctype html><html><body>board</body></html>",
    credential: `c-${frameCount}`,
    methods: [],
  }
}

/** The host's end of the frame's `MessageChannel`. */
class FakePort {
  sent: Record<string, unknown>[] = []
  private readonly listeners = new Set<(event: { data: unknown }) => void>()

  postMessage(message: Record<string, unknown>) {
    this.sent.push(message)
  }
  addEventListener(_: string, listener: (event: { data: unknown }) => void) {
    this.listeners.add(listener)
  }
  removeEventListener(_: string, listener: (event: { data: unknown }) => void) {
    this.listeners.delete(listener)
  }
  start() {}
  close() {}

  /** The frame sends `message` on its end. */
  receive(message: unknown) {
    act(() => {
      for (const listener of [...this.listeners]) listener({ data: message })
    })
  }

  notifications(method: string) {
    return this.sent.filter((message) => message.method === method)
  }

  answerTo(id: number) {
    return this.sent.find((message) => message.id === id)
  }
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{
        extensions: { FR: frameFragment.en, U3: pageFragment.en },
      }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

/** The page's chrome buttons and, optionally, the panel's frame. */
function Page({
  frame = true,
  view = boardView(),
  placement = "page",
  launchTarget = true,
}: {
  frame?: boolean
  view?: PanelView
  placement?: PanelPlacement
  launchTarget?: boolean
}) {
  return (
    <Intl>
      <ExtensionChromeActions buttonClassName="btn" iconClassName="icon" />
      {frame ? (
        <ExtensionFramePanel
          view={view}
          extension={jira(view)}
          placement={placement}
          context={null}
          launchTarget={launchTarget}
        />
      ) : null}
    </Intl>
  )
}

let backend: MockTransport
let lastDoc: FrameDocument | null = null

function show(view: PanelView = boardView()) {
  useExtensionsStore.setState({
    enabled: true,
    phase: "ready",
    extensions: new Map([["acme.jira", jira(view)]]),
    pageTarget: KEY,
  })
}

/** The frame posts its hello with a new port. */
async function connect(): Promise<FakePort> {
  const iframe = (await screen.findByTitle("Board")) as HTMLIFrameElement
  const port = new FakePort()
  const event = new Event("message")
  Object.defineProperties(event, {
    data: {
      value: {
        type: "codeg-frame-hello",
        version: 1,
        credential: lastDoc?.credential,
      },
    },
    source: { value: iframe.contentWindow },
    ports: { value: [port] },
  })
  act(() => {
    window.dispatchEvent(event)
  })
  expect(port.notifications("frame/ready")).toHaveLength(1)
  return port
}

function setPageAction(port: FakePort, id: number, params: unknown) {
  port.receive({ jsonrpc: "2.0", id, method: "ui/setPageAction", params })
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve()
  })
}

function button(name: string): HTMLButtonElement {
  return screen.getByRole("button", { name }) as HTMLButtonElement
}

function badgeOf(name: string): string | null {
  return (
    button(name).querySelector("[data-extension-page-action-badge]")
      ?.textContent ?? null
  )
}

function busyOf(name: string): boolean {
  return (
    button(name).querySelector("[data-extension-page-action-busy]") !== null
  )
}

beforeEach(() => {
  nav.routeId = "extension"
  h.toastError.mockReset()
  backend = createMockTransport({ mode: "tauri" })
  backend.answer("extensions_frame_open", () => {
    lastDoc = doc()
    return lastDoc
  })
  backend.answer("extensions_frame_close", null)
  backend.answer("extensions_frame_resource_base", "http://127.0.0.1:4555/")
  backend.answer("extensions_command_invoke", { kind: "ok", value: null })
  show()
})

afterEach(() => {
  cleanup()
  resetExtensionsStore()
  resetPageFrames()
  lastDoc = null
})

// ---------------------------------------------------------------------------

describe("page header actions", () => {
  it("shows the page panel's actions in manifest order, titled", () => {
    render(<Page frame={false} />)
    const buttons = screen.getAllByRole("button")
    expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual([
      "Refresh",
      "Sync issues",
    ])
    expect(buttons.map((b) => b.getAttribute("title"))).toEqual([
      "Refresh",
      "Sync issues",
    ])
    expect(buttons[0].className).toContain("btn")
    // A frame action waits for the frame; a command does not.
    expect(button("Refresh").disabled).toBe(true)
    expect(button("Sync issues").disabled).toBe(false)
  })

  it("shows nothing for a panel without actions, or with the switch off", () => {
    show(boardView([]))
    const { container, rerender } = render(<Page frame={false} />)
    expect(container.querySelector("button")).toBeNull()

    show()
    act(() => useExtensionsStore.setState({ enabled: false }))
    rerender(<Page frame={false} />)
    expect(container.querySelector("button")).toBeNull()
  })

  it("sends frame/action once the frame is connected", async () => {
    const user = userEvent.setup()
    render(<Page />)
    expect(button("Refresh").disabled).toBe(true)
    const port = await connect()
    expect(button("Refresh").disabled).toBe(false)

    await user.click(button("Refresh"))
    expect(port.notifications("frame/action")).toEqual([
      { jsonrpc: "2.0", method: "frame/action", params: { id: "refresh" } },
    ])
    expect(backend.callsTo("extensions_command_invoke")).toHaveLength(0)
  })

  it("runs a command action's command, without arguments", async () => {
    const user = userEvent.setup()
    render(<Page />)
    const port = await connect()

    await user.click(button("Sync issues"))
    await waitFor(() =>
      expect(backend.callsTo("extensions_command_invoke")).toHaveLength(1)
    )
    expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
      instance: "acme.jira",
      command: "sync",
      args: null,
    })
    expect(port.notifications("frame/action")).toHaveLength(0)

    // A failure is a toast naming the extension.
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    backend.answer("extensions_command_invoke", {
      kind: "error",
      error: { code: -32004, message: "Jira is unreachable" },
    })
    await user.click(button("Sync issues"))
    await waitFor(() =>
      expect(h.toastError).toHaveBeenCalledWith(
        "Jira could not run the command",
        { description: "Jira is unreachable" }
      )
    )
    error.mockRestore()
  })

  it("follows ui/setPageAction: badge, busy, disabled, fields kept", async () => {
    render(<Page />)
    const port = await connect()

    setPageAction(port, 1, { id: "refresh", badge: 5 })
    await flush()
    expect(port.answerTo(1)).toEqual({ jsonrpc: "2.0", id: 1, result: {} })
    expect(badgeOf("Refresh")).toBe("5")

    setPageAction(port, 2, { id: "refresh", badge: 150 })
    await flush()
    expect(badgeOf("Refresh")).toBe("99+")

    // Busy: a spinner, not clickable; the badge is kept.
    setPageAction(port, 3, { id: "refresh", busy: true })
    await flush()
    expect(busyOf("Refresh")).toBe(true)
    expect(button("Refresh").disabled).toBe(true)
    expect(button("Refresh").getAttribute("aria-busy")).toBe("true")
    expect(badgeOf("Refresh")).toBe("99+")

    setPageAction(port, 4, { id: "refresh", busy: false, badge: 0 })
    await flush()
    expect(busyOf("Refresh")).toBe(false)
    expect(button("Refresh").disabled).toBe(false)
    expect(badgeOf("Refresh")).toBeNull()

    setPageAction(port, 5, { id: "refresh", badge: 2 })
    setPageAction(port, 6, { id: "refresh", badge: null })
    await flush()
    expect(badgeOf("Refresh")).toBeNull()

    // A command action has a state too.
    setPageAction(port, 7, { id: "sync", disabled: true })
    await flush()
    expect(button("Sync issues").disabled).toBe(true)
    setPageAction(port, 8, { id: "sync", disabled: null, busy: null })
    await flush()
    expect(button("Sync issues").disabled).toBe(true)
    setPageAction(port, 9, { id: "sync", disabled: false })
    await flush()
    expect(button("Sync issues").disabled).toBe(false)
  })

  it("refuses an unknown id and wrong params", async () => {
    render(<Page />)
    const port = await connect()

    setPageAction(port, 1, { id: "nope", badge: 1 })
    setPageAction(port, 2, { id: "refresh", badge: -1 })
    setPageAction(port, 3, { id: "refresh", badge: 1.5 })
    setPageAction(port, 4, { id: "refresh", busy: "yes" })
    setPageAction(port, 5, { badge: 1 })
    await flush()
    expect(port.answerTo(1)).toMatchObject({ error: { code: -32002 } })
    for (const id of [2, 3, 4, 5]) {
      expect(port.answerTo(id)).toMatchObject({ error: { code: -32602 } })
    }
    expect(badgeOf("Refresh")).toBeNull()
  })

  it.each([
    ["the side panel", "workspace" as PanelPlacement, true],
    ["a page that is not the extension page", "page" as PanelPlacement, false],
  ])(
    "refuses ui/setPageAction from %s, whose frame is not the page's",
    async (_, placement, launchTarget) => {
      render(<Page placement={placement} launchTarget={launchTarget} />)
      const port = await connect()

      setPageAction(port, 1, { id: "refresh", badge: 3 })
      await flush()
      expect(port.answerTo(1)).toMatchObject({ error: { code: -32004 } })
      // The chrome's frame action still waits for the page's frame.
      expect(badgeOf("Refresh")).toBeNull()
      expect(button("Refresh").disabled).toBe(true)
    }
  )

  it("starts over when the frame is closed and opened again", async () => {
    const { rerender } = render(<Page />)
    let port = await connect()
    setPageAction(port, 1, { id: "refresh", badge: 4, disabled: true })
    await flush()
    expect(badgeOf("Refresh")).toBe("4")

    rerender(<Page frame={false} />)
    expect(badgeOf("Refresh")).toBeNull()
    expect(button("Refresh").disabled).toBe(true)

    rerender(<Page />)
    port = await connect()
    expect(badgeOf("Refresh")).toBeNull()
    expect(button("Refresh").disabled).toBe(false)
    expect(port.answerTo(1)).toBeUndefined()
  })

  it("starts over when the extension's activation moves on", async () => {
    render(<Page />)
    const port = await connect()
    setPageAction(port, 1, { id: "refresh", badge: 4 })
    await flush()
    expect(badgeOf("Refresh")).toBe("4")

    act(() => {
      useExtensionsStore.setState({
        extensions: new Map([["acme.jira", jira(boardView(), "a2")]]),
      })
    })
    expect(badgeOf("Refresh")).toBeNull()
    expect(button("Refresh").disabled).toBe(true)
    expect(port.notifications("frame/revoked")).toHaveLength(1)
  })

  it("widens the desktop corner by a slot per action past two, on the page only", () => {
    const { result, rerender } = renderHook(() =>
      useExtensionPageActionsWidth()
    )
    expect(result.current).toBe(0)

    act(() =>
      show(
        boardView([
          ...ACTIONS,
          { id: "add", title: { en: "Add" }, icon: "plus", command: "sync" },
        ])
      )
    )
    expect(result.current).toBe(SLOT_WIDTH)

    nav.routeId = "tasks"
    rerender()
    expect(result.current).toBe(0)
  })

  it("caps the badge at 99+", () => {
    expect(pageActionBadgeText(1)).toBe("1")
    expect(pageActionBadgeText(99)).toBe("99")
    expect(pageActionBadgeText(100)).toBe("99+")
  })
})
