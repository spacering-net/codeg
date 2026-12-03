import { type ReactElement } from "react"
import { act, cleanup, render, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import type { Transport } from "@/lib/transport"

const mockTransportRef = vi.hoisted(() => ({
  current: null as Transport | null,
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => {
    if (!mockTransportRef.current) throw new Error("mock transport not set")
    return mockTransportRef.current
  },
  getActiveRemoteConnectionId: () => null,
  onActiveTransportChange: () => () => {},
}))

import { __resetHostScopeForTests } from "@/lib/host-plugins"
import { buildDocument, HostPluginSurface } from "./host-plugin-surface"

class FakeMessagePort {
  onmessage: ((event: { data: unknown }) => void) | null = null
  closed = false
  peer!: FakeMessagePort
  posted: unknown[] = []

  postMessage(data: unknown) {
    if (this.closed) return
    this.posted.push(data)
    if (this.peer && !this.peer.closed) {
      this.peer.onmessage?.({ data })
    }
  }

  close() {
    this.closed = true
  }
}

class FakeMessageChannel {
  port1: FakeMessagePort
  port2: FakeMessagePort

  constructor() {
    this.port1 = new FakeMessagePort()
    this.port2 = new FakeMessagePort()
    this.port1.peer = this.port2
    this.port2.peer = this.port1
  }
}

function createMockTransport(
  callImpl?: (
    method: string,
    args?: Record<string, unknown>
  ) => Promise<unknown>
) {
  const listeners = new Map<string, Set<(payload: unknown) => void>>()
  const call = vi.fn(async (method: string, args?: Record<string, unknown>) => {
    if (method === "host_plugins_client_html") {
      return "<main>plugin-body</main>"
    }
    if (callImpl) return callImpl(method, args)
    return null
  })
  const subscribe = vi.fn(
    async <T,>(channel: string, handler: (payload: T) => void) => {
      let set = listeners.get(channel)
      if (!set) {
        set = new Set()
        listeners.set(channel, set)
      }
      const wrapped = handler as (payload: unknown) => void
      set.add(wrapped)
      return () => {
        set?.delete(wrapped)
      }
    }
  )
  const emit = (channel: string, payload: unknown) => {
    for (const handler of listeners.get(channel) ?? []) {
      handler(payload)
    }
  }
  const transport: Transport = {
    isDesktop: () => false,
    call: call as Transport["call"],
    subscribe: subscribe as Transport["subscribe"],
  }
  return { transport, call, subscribe, emit }
}

function withIntl(ui: ReactElement) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

function extractHandshakeKey(srcDoc: string): string {
  const match = srcDoc.match(/const key = "([0-9a-f]+)"/)
  if (!match) throw new Error("Handshake key not found in srcDoc")
  return match[1]
}

function connectFrame(iframe: HTMLIFrameElement) {
  const key = extractHandshakeKey(iframe.getAttribute("srcdoc") ?? "")
  const received: unknown[] = []
  let framePort: FakeMessagePort | null = null

  const fakeWindow = {
    postMessage: (data: unknown, _origin: string, transfer?: unknown[]) => {
      if (
        typeof data === "object" &&
        data !== null &&
        (data as { type?: string }).type === "codeg-plugin-port" &&
        Array.isArray(transfer) &&
        transfer[0] instanceof FakeMessagePort
      ) {
        framePort = transfer[0]
        framePort.onmessage = ({ data: msg }) => {
          received.push(msg)
        }
        framePort.postMessage({ type: "authenticate", key })
      }
    },
  }

  Object.defineProperty(iframe, "contentWindow", {
    configurable: true,
    value: fakeWindow,
  })

  const readyEvent = new Event("message")
  Object.defineProperties(readyEvent, {
    origin: { value: "null" },
    source: { value: fakeWindow },
    data: { value: { type: "codeg-plugin-ready", key } },
  })
  window.dispatchEvent(readyEvent)

  return {
    key,
    received,
    get port() {
      return framePort
    },
  }
}

describe("buildDocument", () => {
  it("injects CSP with font-src data: and bridge script inside existing <head> without duplicating <!doctype html>", () => {
    const raw =
      '<!doctype html><html lang="en"><head><title>Plugin</title></head><body><main>hi</main></body></html>'
    const doc = buildDocument(raw, "abc123")

    expect(doc.match(/<!doctype html>/gi)).toHaveLength(1)
    expect(doc).toContain("font-src data:")
    expect(doc).toContain('http-equiv="Content-Security-Policy"')
    expect(doc).toContain("onContextUpdate")
    const headOpenIndex = doc.indexOf("<head>")
    const cspIndex = doc.indexOf('http-equiv="Content-Security-Policy"')
    const titleIndex = doc.indexOf("<title>Plugin</title>")
    expect(headOpenIndex).toBeGreaterThan(-1)
    expect(cspIndex).toBeGreaterThan(headOpenIndex)
    expect(cspIndex).toBeLessThan(titleIndex)
  })

  it("wraps fragment HTML cleanly with a single <!doctype html> and <head>", () => {
    const doc = buildDocument("<main>fragment</main>", "deadbeef")
    expect(doc.match(/<!doctype html>/gi)).toHaveLength(1)
    expect(doc).toContain("<head>")
    expect(doc).toContain("font-src data:")
    expect(doc).toContain("<body>\n<main>fragment</main>\n</body>")
  })
})

describe("HostPluginSurface clientSurface context, isolation & Wave 0B upgrades", () => {
  const originalMessageChannel = globalThis.MessageChannel

  beforeEach(() => {
    vi.clearAllMocks()
    __resetHostScopeForTests()
    globalThis.MessageChannel =
      FakeMessageChannel as unknown as typeof MessageChannel
  })

  afterEach(() => {
    cleanup()
    globalThis.MessageChannel = originalMessageChannel
    mockTransportRef.current = null
  })

  it("delivers full slot/workspace/session context and isolates lifecycle events", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    const { getByTitle } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.session"
          title="Session Notes"
          context={{
            type: "clientSurface",
            slot: "sessionHeader",
            id: "notes",
            folderId: 42,
            conversationId: 7,
            sessionKey: "tab-7",
          }}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Session Notes")
    )) as HTMLIFrameElement
    expect(iframe.getAttribute("sandbox")).toBe("allow-scripts")
    expect(iframe.getAttribute("referrerpolicy")).toBe("no-referrer")

    await act(async () => {})
    const session = connectFrame(iframe)
    expect(session.received[0]).toEqual({
      type: "context",
      context: {
        type: "clientSurface",
        slot: "sessionHeader",
        id: "notes",
        folderId: 42,
        conversationId: 7,
        sessionKey: "tab-7",
        locale: "en",
      },
    })

    await waitFor(() => {
      expect(mock.subscribe).toHaveBeenCalledWith(
        "host-plugins://event",
        expect.any(Function)
      )
    })

    mock.emit("host-plugins://event", {
      pluginId: "other.plugin",
      event: "session.turn.completed",
      folderId: 42,
      conversationId: 7,
      data: { ignored: true },
    })
    mock.emit("host-plugins://event", {
      pluginId: "acme.session",
      event: "session.turn.completed",
      folderId: 99,
      conversationId: 7,
      data: { ignored: true },
    })
    mock.emit("host-plugins://event", {
      pluginId: "acme.session",
      event: "session.turn.completed",
      folderId: 42,
      conversationId: 8,
      data: { ignored: true },
    })
    mock.emit("host-plugins://event", {
      pluginId: "acme.session",
      event: "session.turn.completed",
      folderId: 42,
      conversationId: 7,
      data: { ok: true },
    })

    expect(session.received).toHaveLength(2)
    expect(session.received[1]).toEqual({
      type: "event",
      value: {
        pluginId: "acme.session",
        event: "session.turn.completed",
        folderId: 42,
        conversationId: 7,
        data: { ok: true },
      },
    })
  })

  it("pushes context-update over MessagePort without remounting iframe or redoing handshake when contextData/updatedAt change", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    const { getByTitle, rerender } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.live"
          title="Live Card"
          context={{
            type: "workspacePanel",
            id: "panel-1",
            folderId: 10,
          }}
          contextData={{ count: 1 }}
          updatedAt="2026-12-03T10:00:00Z"
        />
      )
    )

    const initialFrame = (await waitFor(() =>
      getByTitle("Live Card")
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(initialFrame)
    const hostPort = session.port!.peer

    expect(session.received[0]).toEqual({
      type: "context",
      context: {
        type: "workspacePanel",
        id: "panel-1",
        folderId: 10,
        locale: "en",
        data: { count: 1 },
        updatedAt: "2026-12-03T10:00:00Z",
      },
    })

    rerender(
      withIntl(
        <HostPluginSurface
          pluginId="acme.live"
          title="Live Card"
          context={{
            type: "workspacePanel",
            id: "panel-1",
            folderId: 10,
          }}
          contextData={{ count: 2 }}
          updatedAt="2026-12-03T10:01:00Z"
        />
      )
    )

    const updatedFrame = getByTitle("Live Card") as HTMLIFrameElement
    // Exact same iframe DOM element, same handshake key, port remains open!
    expect(updatedFrame).toBe(initialFrame)
    expect(extractHandshakeKey(updatedFrame.getAttribute("srcdoc") ?? "")).toBe(
      session.key
    )
    expect(hostPort.closed).toBe(false)
    expect(session.received).toHaveLength(2)
    expect(session.received[1]).toEqual({
      type: "context-update",
      data: { count: 2 },
      updatedAt: "2026-12-03T10:01:00Z",
    })
  })

  it("clamps controlled resize messages to [48, 480] px and respects autoResize=false", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    const { getByTitle, rerender } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.resize"
          title="Resizable Surface"
          context={{ type: "settingsPanel", id: "cfg" }}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Resizable Surface")
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)

    act(() => {
      session.port!.postMessage({ type: "resize", height: 9999 })
    })
    expect(iframe.style.height).toBe("480px")

    act(() => {
      session.port!.postMessage({ type: "resize", height: 10 })
    })
    expect(iframe.style.height).toBe("48px")

    act(() => {
      session.port!.postMessage({ type: "resize", height: 240 })
    })
    expect(iframe.style.height).toBe("240px")

    rerender(
      withIntl(
        <HostPluginSurface
          pluginId="acme.resize"
          title="Resizable Surface"
          context={{ type: "settingsPanel", id: "cfg" }}
          autoResize={false}
        />
      )
    )
    expect(iframe.style.height).toBe("")
  })

  it("passes conversationId through window.codeg.call for saved sessionHeader and composer surfaces", async () => {
    const mock = createMockTransport(async (method) => {
      if (method === "host_plugins_call") return { ok: true }
      return null
    })
    mockTransportRef.current = mock.transport

    const { getByTitle } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.session"
          title="Header Call Surface"
          context={{
            type: "clientSurface",
            slot: "sessionHeader",
            id: "notes",
            folderId: 42,
            conversationId: 77,
            sessionKey: "tab-77",
          }}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Header Call Surface")
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)

    await act(async () => {
      session.port!.postMessage({
        id: 1,
        operation: "call",
        json: JSON.stringify({ method: "summarize", input: { limit: 5 } }),
      })
      await Promise.resolve()
    })

    expect(mock.call).toHaveBeenCalledWith("host_plugins_call", {
      pluginId: "acme.session",
      method: "summarize",
      input: { limit: 5 },
      conversationId: 77,
    })
    expect(session.received[1]).toEqual({
      id: 1,
      ok: true,
      value: { ok: true },
    })
  })

  it("restarts the iframe and closes the previous port when session context changes", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    const { getByTitle, rerender } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.composer"
          title="Prompt Helper"
          context={{
            type: "clientSurface",
            slot: "composer",
            id: "helper",
            folderId: 1,
            conversationId: 10,
            sessionKey: "tab-a",
          }}
        />
      )
    )

    const firstFrame = (await waitFor(() =>
      getByTitle("Prompt Helper")
    )) as HTMLIFrameElement
    await act(async () => {})
    const first = connectFrame(firstFrame)
    const firstHostPort = first.port!.peer

    rerender(
      withIntl(
        <HostPluginSurface
          pluginId="acme.composer"
          title="Prompt Helper"
          context={{
            type: "clientSurface",
            slot: "composer",
            id: "helper",
            folderId: 2,
            conversationId: 20,
            sessionKey: "tab-b",
          }}
        />
      )
    )

    const secondFrame = getByTitle("Prompt Helper") as HTMLIFrameElement
    const second = connectFrame(secondFrame)

    expect(firstHostPort.closed).toBe(true)
    expect(second.key).not.toBe(first.key)
    expect(second.received[0]).toEqual({
      type: "context",
      context: {
        type: "clientSurface",
        slot: "composer",
        id: "helper",
        folderId: 2,
        conversationId: 20,
        sessionKey: "tab-b",
        locale: "en",
      },
    })
  })

  it("does not forward workspace-bound events into a folderless chat surface", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    const { getByTitle } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.composer"
          title="Prompt Helper"
          context={{
            type: "clientSurface",
            slot: "composer",
            id: "helper",
            folderId: null,
            conversationId: null,
            sessionKey: "chat-draft-1",
          }}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Prompt Helper")
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)

    await waitFor(() => {
      expect(mock.subscribe).toHaveBeenCalledWith(
        "host-plugins://event",
        expect.any(Function)
      )
    })

    mock.emit("host-plugins://event", {
      pluginId: "acme.composer",
      event: "workspace.open.after",
      folderId: 5,
      data: { path: "/secret" },
    })

    expect(session.received).toHaveLength(1)
  })

  it("exposes window.codeg.composer.insertText only for composer surfaces with a handler and rejects invalid payloads", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport
    const onComposerInsertText = vi.fn((text: string) => ({
      inserted: true as const,
      length: text.length,
    }))

    const { getByTitle } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.composer"
          title="Composer Helper"
          context={{
            type: "clientSurface",
            slot: "composer",
            id: "draft",
            folderId: 5,
            conversationId: null,
            sessionKey: "tab-5",
          }}
          onComposerInsertText={onComposerInsertText}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Composer Helper")
    )) as HTMLIFrameElement
    expect(iframe.getAttribute("srcdoc")).toContain("api.composer =")

    await act(async () => {})
    const session = connectFrame(iframe)

    await act(async () => {
      session.port!.postMessage({
        id: 1,
        operation: "composer",
        json: JSON.stringify({ type: "insertText", text: "Line 1\r\nLine 2" }),
      })
      await Promise.resolve()
    })
    expect(onComposerInsertText).toHaveBeenCalledWith("Line 1\nLine 2")
    expect(session.received[1]).toEqual({
      id: 1,
      ok: true,
      value: { inserted: true, length: 13 },
    })

    // Empty text must be rejected.
    await act(async () => {
      session.port!.postMessage({
        id: 2,
        operation: "composer",
        json: JSON.stringify({ type: "insertText", text: "" }),
      })
      await Promise.resolve()
    })
    expect(session.received[2]).toEqual({
      id: 2,
      ok: false,
      error: "Composer text must be non-empty",
    })
  })

  it("delivers pluginDetail, activationPanel, and screen contexts without exposing composer insert", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    for (const surfaceType of [
      "pluginDetail",
      "activationPanel",
      "screen",
    ] as const) {
      const { getByTitle, unmount } = render(
        withIntl(
          <HostPluginSurface
            pluginId="acme.nav"
            title={`Surface ${surfaceType}`}
            context={{ type: surfaceType, id: `${surfaceType}-id` }}
          />
        )
      )
      const iframe = (await waitFor(() =>
        getByTitle(`Surface ${surfaceType}`)
      )) as HTMLIFrameElement
      expect(iframe.getAttribute("srcdoc")).not.toContain("api.composer =")
      await act(async () => {})
      const session = connectFrame(iframe)
      expect(session.received[0]).toEqual({
        type: "context",
        context: {
          type: surfaceType,
          id: `${surfaceType}-id`,
          folderId: undefined,
          locale: "en",
        },
      })
      unmount()
    }
  })

  it("delivers scoped host-plugins://plugin-event notifications and blocks cross-plugin/workspace/session leaks", async () => {
    const mock = createMockTransport()
    mockTransportRef.current = mock.transport

    const { getByTitle } = render(
      withIntl(
        <HostPluginSurface
          pluginId="codeg.metrics-consumer"
          title="Workspace Metrics"
          context={{
            type: "clientSurface",
            slot: "sessionHeader",
            id: "metrics",
            folderId: 7,
            conversationId: 42,
            sessionKey: "tab-42",
          }}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Workspace Metrics")
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)

    await waitFor(() => {
      expect(mock.subscribe).toHaveBeenCalledWith(
        "host-plugins://plugin-event",
        expect.any(Function)
      )
    })

    // Matching workspace event -> forwarded
    const validEvent = {
      pluginId: "codeg.metrics-consumer",
      event: "metrics.summary",
      scope: "workspace",
      folderId: 7,
      conversationId: null,
      payload: { fileCount: 7, score: 14 },
      emittedAt: "2026-12-03T10:00:00Z",
    }
    mock.emit("host-plugins://plugin-event", validEvent)

    // Wrong plugin -> blocked
    mock.emit("host-plugins://plugin-event", {
      ...validEvent,
      pluginId: "acme.other",
    })
    // Wrong workspace -> blocked
    mock.emit("host-plugins://plugin-event", {
      ...validEvent,
      folderId: 99,
    })
    // Wrong session -> blocked
    mock.emit("host-plugins://plugin-event", {
      pluginId: "codeg.metrics-consumer",
      event: "metrics.turn",
      scope: "session",
      folderId: 7,
      conversationId: 999,
      payload: { turn: 2 },
      emittedAt: "2026-12-03T10:01:00Z",
    })

    expect(session.received).toHaveLength(2)
    expect(session.received[1]).toEqual({
      type: "event",
      value: validEvent,
    })
  })
})
