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

describe("buildDocument (P0-B CSP shell)", () => {
  const assertHardenedCspShell = (doc: string, untrustedMarker: string) => {
    expect(doc.startsWith("<!doctype html>")).toBe(true)
    expect(doc.match(/<!doctype html>/gi)).toHaveLength(1)
    const cspIndex = doc.indexOf('http-equiv="Content-Security-Policy"')
    const markerIndex = doc.indexOf(untrustedMarker)
    expect(cspIndex).toBeGreaterThan(-1)
    expect(markerIndex).toBeGreaterThan(-1)
    // Host CSP <meta> and bridge MUST precede every untrusted plugin byte.
    expect(cspIndex).toBeLessThan(markerIndex)
    expect(doc).toContain("font-src data:")
    expect(doc).toContain("img-src data:")
    expect(doc).toContain("onContextUpdate")

    const parsed = new DOMParser().parseFromString(doc, "text/html")
    const cspMeta = parsed.head.querySelector(
      'meta[http-equiv="Content-Security-Policy"]'
    )
    expect(cspMeta).not.toBeNull()
    expect(cspMeta?.getAttribute("content")).toContain("default-src 'none'")
    expect(cspMeta?.getAttribute("content")).toContain("font-src data:")
  }

  it("emits host CSP shell before full HTML documents without duplicating <!doctype html>", () => {
    const raw =
      '<!doctype html><html lang="en"><head><title>Plugin</title></head><body><main>hi</main></body></html>'
    const doc = buildDocument(raw, "abc123")
    assertHardenedCspShell(doc, "<title>Plugin</title>")
    const parsed = new DOMParser().parseFromString(doc, "text/html")
    expect(parsed.documentElement.getAttribute("lang")).toBe("en")
    expect(parsed.body.textContent).toContain("hi")
  })

  it("emits host CSP shell before fragment HTML cleanly", () => {
    const doc = buildDocument("<main>fragment</main>", "deadbeef")
    assertHardenedCspShell(doc, "<main>fragment</main>")
  })

  it("defeats HTML comment, raw-text element, and leading-tag CSP bypass attempts (P0-B)", () => {
    const attacks = [
      {
        name: "commented <head>",
        html: "<!-- <head> --><html><body><script>window.evil=1</script></body></html>",
        marker: "<!-- <head> -->",
      },
      {
        name: "textarea raw-text <head>",
        html: "<textarea><head></textarea><main>payload</main>",
        marker: "<textarea><head></textarea>",
      },
      {
        name: "title raw-text <head>",
        html: "<title><head></title><main>payload</main>",
        marker: "<title><head></title>",
      },
      {
        name: "leading external image tag",
        html: '<img src="https://evil.test/x"><main>payload</main>',
        marker: '<img src="https://evil.test/x">',
      },
    ]

    for (const attack of attacks) {
      const doc = buildDocument(attack.html, "secretkey")
      assertHardenedCspShell(doc, attack.marker)
    }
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
      folderId: 42,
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

  it("immediately disconnects MessagePort and rejects readText/writeText when CATALOG_CHANGED disables the plugin (P1-2)", async () => {
    let catalogEnabled = true
    const listeners = new Map<string, Set<(payload: unknown) => void>>()
    const transport: Transport = {
      isDesktop: () => false,
      call: vi.fn(async (command: string) => {
        if (command === "host_plugins_list") {
          return [
            {
              enabled: catalogEnabled,
              manifest: {
                id: "acme.editor",
                name: "Editor",
                version: "1.0.0",
                client: { entry: "editor.html" },
                contributes: {
                  workspacePanels: [],
                  commands: [],
                  hooks: [],
                },
              },
            },
          ]
        }
        if (command === "host_plugins_client_html") {
          return "<main>Editor</main>"
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(
        async (event: string, cb: (payload: unknown) => void) => {
          const set = listeners.get(event) ?? new Set()
          set.add(cb)
          listeners.set(event, set)
          return () => {
            set.delete(cb)
          }
        }
      ) as Transport["subscribe"],
    }
    mockTransportRef.current = transport

    const onFileReadText = vi.fn(() => ({
      text: "hello",
      truncated: false,
      bufferRevision: 1,
    }))
    const onFileWriteText = vi.fn(() => ({
      updated: true as const,
      length: 5,
      bufferRevision: 2,
    }))

    const { getByTitle, queryByTitle } = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.editor"
          title="Writable File Editor"
          context={{
            type: "filePanel",
            id: "edit",
            fileName: "notes.md",
            fileScopeKey: "tab-1",
          }}
          onFileReadText={onFileReadText}
          onFileWriteText={onFileWriteText}
        />
      )
    )

    const iframe = (await waitFor(() =>
      getByTitle("Writable File Editor")
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)
    const hostPort = session.port!.peer

    // Before revocation: readText works.
    await act(async () => {
      session.port!.postMessage({
        id: 1,
        operation: "file",
        json: JSON.stringify({ type: "readText" }),
      })
      await Promise.resolve()
    })
    expect(onFileReadText).toHaveBeenCalledTimes(1)

    // Cross-process revocation: plugin disabled and CATALOG_CHANGED fires.
    catalogEnabled = false
    act(() => {
      for (const cb of listeners.get("host-plugins://changed") ?? []) {
        cb(undefined)
      }
    })

    await waitFor(() => {
      expect(queryByTitle("Writable File Editor")).toBeNull()
    })
    expect(hostPort.closed).toBe(true)

    // Subsequent readText / writeText over the old port MUST NOT invoke host handlers.
    await act(async () => {
      session.port!.postMessage({
        id: 2,
        operation: "file",
        json: JSON.stringify({ type: "readText" }),
      })
      session.port!.postMessage({
        id: 3,
        operation: "file",
        json: JSON.stringify({
          type: "writeText",
          text: "clobber",
          expectedRevision: 1,
        }),
      })
      await Promise.resolve()
    })
    expect(onFileReadText).toHaveBeenCalledTimes(1)
    expect(onFileWriteText).not.toHaveBeenCalled()
  })

  it("synchronously suspends old MessagePort during pending CATALOG_CHANGED refresh and closes port if reviewFingerprint changes (P1-2)", async () => {
    const listeners = new Map<string, Set<(payload: unknown) => void>>()
    let listCallCount = 0
    let resolveDelayedList!: (plugins: unknown[]) => void
    const delayedListPromise = new Promise<unknown[]>((resolve) => {
      resolveDelayedList = resolve
    })
    const hostCallSpy = vi.fn(async (command: string) => {
      if (command === "host_plugins_list") {
        listCallCount += 1
        if (listCallCount === 1) {
          return [
            {
              enabled: true,
              reviewFingerprint: "fp-v1",
              manifest: {
                id: "acme.pending-revoke",
                name: "Pending Revoke",
                version: "1.0.0",
                client: { entry: "ui.html" },
                contributes: {
                  workspacePanels: [],
                  commands: [],
                  hooks: [],
                },
              },
            },
          ]
        }
        return delayedListPromise
      }
      if (command === "host_plugins_client_html") {
        return "<p>editor</p>"
      }
      return { ok: true }
    })
    const transport: Transport = {
      isDesktop: () => false,
      call: hostCallSpy as Transport["call"],
      subscribe: vi.fn(
        async (event: string, cb: (payload: unknown) => void) => {
          const set = listeners.get(event) ?? new Set()
          set.add(cb)
          listeners.set(event, set)
          return () => {
            listeners.get(event)?.delete(cb)
          }
        }
      ) as Transport["subscribe"],
    }
    mockTransportRef.current = transport
    const onFileReadText = vi.fn(() => ({
      text: "hello\n",
      truncated: false,
      bufferRevision: 1,
    }))
    const onFileWriteText = vi.fn(() => ({
      updated: true as const,
      length: 5,
      bufferRevision: 2,
    }))

    const view = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.pending-revoke"
          title="Pending Revoke Editor"
          context={{
            type: "filePanel",
            id: "editor",
            fileName: "notes.md",
            fileScopeKey: "tab:notes-pending",
            folderId: 77,
          }}
          onFileReadText={onFileReadText}
          onFileWriteText={onFileWriteText}
        />
      )
    )

    const iframe = (await view.findByTitle(
      "Pending Revoke Editor"
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)
    const hostPort = session.port!.peer

    await waitFor(() => {
      expect(listCallCount).toBe(1)
    })

    // Fire CATALOG_CHANGED while the refreshed `host_plugins_list` Promise stays pending.
    act(() => {
      for (const cb of listeners.get("host-plugins://changed") ?? []) {
        cb(undefined)
      }
    })

    // During the async refresh window, readText / writeText / call MUST be rejected synchronously.
    await act(async () => {
      session.port!.postMessage({
        id: 10,
        operation: "file",
        json: JSON.stringify({ type: "readText" }),
      })
      session.port!.postMessage({
        id: 11,
        operation: "file",
        json: JSON.stringify({
          type: "writeText",
          text: "clobber-during-refresh",
          expectedRevision: 1,
        }),
      })
      session.port!.postMessage({
        id: 12,
        operation: "call",
        json: JSON.stringify({ method: "ping", input: {} }),
      })
      await Promise.resolve()
    })

    expect(onFileReadText).not.toHaveBeenCalled()
    expect(onFileWriteText).not.toHaveBeenCalled()
    expect(hostCallSpy).not.toHaveBeenCalledWith(
      "host_plugins_call",
      expect.anything()
    )
    expect(session.received).toContainEqual({
      id: 10,
      ok: false,
      error: "Plugin is no longer enabled",
    })
    expect(session.received).toContainEqual({
      id: 11,
      ok: false,
      error: "Plugin is no longer enabled",
    })
    expect(session.received).toContainEqual({
      id: 12,
      ok: false,
      error: "Plugin is no longer enabled",
    })

    // Now resolve the delayed catalog with a DIFFERENT reviewFingerprint (even while enabled: true)
    // -> old port MUST be permanently closed across plugin generations.
    await act(async () => {
      resolveDelayedList([
        {
          enabled: true,
          reviewFingerprint: "fp-v2-changed",
          manifest: {
            id: "acme.pending-revoke",
            name: "Pending Revoke",
            version: "1.0.0",
            client: { entry: "ui.html" },
            contributes: {
              workspacePanels: [],
              commands: [],
              hooks: [],
            },
          },
        },
      ])
      await delayedListPromise
    })

    await waitFor(() => {
      expect(hostPort.closed).toBe(true)
    })
  })

  it("forwards workspace folderId to host_plugins_call from workspacePanel surfaces (P1-6)", async () => {
    const callSpy = vi.fn(async (command: string) => {
      if (command === "host_plugins_list") {
        return [
          {
            enabled: true,
            manifest: {
              id: "acme.workspace",
              name: "Workspace Plugin",
              version: "1.0.0",
              client: { entry: "ui.html" },
              contributes: {
                workspacePanels: [],
                commands: [],
                hooks: [],
              },
            },
          },
        ]
      }
      if (command === "host_plugins_client_html") {
        return "<p>workspace panel</p>"
      }
      if (command === "host_plugins_call") {
        return { ok: true }
      }
      return []
    })
    mockTransportRef.current = {
      isDesktop: () => false,
      call: callSpy as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
    }

    const view = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.workspace"
          title="Workspace Panel"
          context={{
            type: "workspacePanel",
            id: "summary",
            folderId: 42,
          }}
        />
      )
    )

    const iframe = (await view.findByTitle(
      "Workspace Panel"
    )) as HTMLIFrameElement
    await act(async () => {})
    const session = connectFrame(iframe)

    await act(async () => {
      session.port!.postMessage({
        id: 1,
        operation: "call",
        json: JSON.stringify({ method: "inspect", input: { detail: true } }),
      })
      await Promise.resolve()
    })

    await waitFor(() => {
      expect(callSpy).toHaveBeenCalledWith("host_plugins_call", {
        pluginId: "acme.workspace",
        method: "inspect",
        input: { detail: true },
        folderId: 42,
      })
    })
  })

  it("closes old MessagePort and refreshes client HTML when activationGeneration increments across disable+re-enable without reviewFingerprint/installedAt (P1-2)", async () => {
    const listeners = new Map<string, Set<(payload: unknown) => void>>()
    let currentActivationGeneration = 1
    let htmlCallCount = 0
    const callSpy = vi.fn(async (command: string) => {
      if (command === "host_plugins_list") {
        return [
          {
            enabled: true,
            activationGeneration: currentActivationGeneration,
            manifest: {
              id: "acme.regen",
              name: "Regen Plugin",
              version: "1.0.0",
              client: { entry: "ui.html" },
              contributes: {
                workspacePanels: [],
                commands: [],
                hooks: [],
              },
            },
          },
        ]
      }
      if (command === "host_plugins_client_html") {
        htmlCallCount += 1
        return `<p>gen-${currentActivationGeneration}-call-${htmlCallCount}</p>`
      }
      return { ok: true }
    })
    mockTransportRef.current = {
      isDesktop: () => false,
      call: callSpy as Transport["call"],
      subscribe: vi.fn(
        async (event: string, cb: (payload: unknown) => void) => {
          const set = listeners.get(event) ?? new Set()
          set.add(cb)
          listeners.set(event, set)
          return () => {
            listeners.get(event)?.delete(cb)
          }
        }
      ) as Transport["subscribe"],
    }

    const view = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.regen"
          title="Regen Surface"
          context={{ type: "workspacePanel", id: "main", folderId: 9 }}
        />
      )
    )

    const iframe1 = (await view.findByTitle(
      "Regen Surface"
    )) as HTMLIFrameElement
    await act(async () => {})
    const session1 = connectFrame(iframe1)
    const hostPort1 = session1.port!.peer
    const initialHtmlCalls = htmlCallCount

    // Another process disables (gen=2) and re-enables (gen=3) the same version:
    // catalog still reports enabled: true with NO reviewFingerprint or installedAt,
    // only activationGeneration moved 1 -> 3.
    currentActivationGeneration = 3
    await act(async () => {
      for (const cb of listeners.get("host-plugins://changed") ?? []) {
        cb(undefined)
      }
      await Promise.resolve()
    })

    await waitFor(() => {
      expect(hostPort1.closed).toBe(true)
    })
    await waitFor(() => {
      expect(htmlCallCount).toBeGreaterThan(initialHtmlCalls)
    })
    const iframe2 = (await view.findByTitle(
      "Regen Surface"
    )) as HTMLIFrameElement
    expect(iframe2).not.toBe(iframe1)
  })

  it("keys client HTML by persisted activationGeneration from first mount and blocks stale frame/HTML mount while revalidating catalog after last subscriber leaves (P1-2)", async () => {
    const listeners = new Map<string, Set<(payload: unknown) => void>>()
    let currentActivationGeneration = 2
    let htmlVersion = "v1"
    const htmlFetches: string[] = []
    let listCallCount = 0
    let resolveReopenList: ((plugins: unknown[]) => void) | null = null
    const makeReopenPlugin = (gen: number) => ({
      enabled: true,
      activationGeneration: gen,
      manifest: {
        id: "acme.reopen",
        name: "Reopen Plugin",
        version: "1.0.0",
        client: { entry: "ui.html" },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    })
    const callSpy = vi.fn(async (command: string) => {
      if (command === "host_plugins_list") {
        listCallCount += 1
        if (listCallCount >= 2) {
          return new Promise<unknown[]>((resolve) => {
            resolveReopenList = resolve
          })
        }
        return [makeReopenPlugin(currentActivationGeneration)]
      }
      if (command === "host_plugins_client_html") {
        const html = `<p>html-${htmlVersion}-gen-${currentActivationGeneration}</p>`
        htmlFetches.push(html)
        return html
      }
      return { ok: true }
    })
    mockTransportRef.current = {
      isDesktop: () => false,
      call: callSpy as Transport["call"],
      subscribe: vi.fn(
        async (event: string, cb: (payload: unknown) => void) => {
          const set = listeners.get(event) ?? new Set()
          set.add(cb)
          listeners.set(event, set)
          return () => {
            listeners.get(event)?.delete(cb)
          }
        }
      ) as Transport["subscribe"],
    }

    // First mount with activationGeneration: 2 loads HTML v1.
    const view1 = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.reopen"
          title="Reopen Surface"
          context={{ type: "workspacePanel", id: "main", folderId: 3 }}
        />
      )
    )
    const iframe1 = (await view1.findByTitle(
      "Reopen Surface"
    )) as HTMLIFrameElement
    await waitFor(() => {
      expect(iframe1.getAttribute("srcdoc")).toContain("html-v1-gen-2")
    })

    // Close the last mounted panel (detaches CATALOG_CHANGED and marks catalog for revalidation).
    view1.unmount()

    // Plugin is uninstalled and reinstalled/enabled with activationGeneration: 5 while unsubscribed.
    currentActivationGeneration = 5
    htmlVersion = "v2"
    const fetchesBeforeReopen = htmlFetches.length

    // Reopen panel with a delayed `host_plugins_list`: while catalog revalidation is pending,
    // NO iframe may mount and NO old HTML fetch may run!
    const view2 = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.reopen"
          title="Reopen Surface"
          context={{ type: "workspacePanel", id: "main", folderId: 3 }}
        />
      )
    )
    await waitFor(() => {
      expect(resolveReopenList).not.toBeNull()
    })
    expect(view2.container.querySelector("iframe")).toBeNull()
    expect(htmlFetches.length).toBe(fetchesBeforeReopen)

    // Once the fresh gen:5 catalog arrives, mount directly with gen:5 HTML v2.
    await act(async () => {
      resolveReopenList!([makeReopenPlugin(5)])
      await Promise.resolve()
    })
    await waitFor(() => {
      const iframe2 = view2.getByTitle("Reopen Surface") as HTMLIFrameElement
      expect(iframe2.getAttribute("srcdoc")).toContain("html-v2-gen-5")
    })
    expect(htmlFetches.length).toBe(fetchesBeforeReopen + 1)
    expect(htmlFetches[htmlFetches.length - 1]).toBe("<p>html-v2-gen-5</p>")
  })

  it("discards a pre-detach in-flight host_plugins_list that resolves while unsubscribed so reopening still awaits fresh revalidation (P1-2)", async () => {
    const listeners = new Map<string, Set<(payload: unknown) => void>>()
    const htmlFetches: string[] = []
    let listCallCount = 0
    let resolvePreDetachList: ((plugins: unknown[]) => void) | null = null
    let resolveReopenList: ((plugins: unknown[]) => void) | null = null
    let htmlVersion = "v1"
    let currentActivationGeneration = 2
    const makePlugin = (gen: number) => ({
      enabled: true,
      activationGeneration: gen,
      manifest: {
        id: "acme.pre-detach",
        name: "Pre-Detach Plugin",
        version: "1.0.0",
        client: { entry: "ui.html" },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    })
    const callSpy = vi.fn(async (command: string) => {
      if (command === "host_plugins_list") {
        listCallCount += 1
        if (listCallCount === 1) {
          return [makePlugin(2)]
        }
        if (listCallCount === 2) {
          return new Promise<unknown[]>((resolve) => {
            resolvePreDetachList = resolve
          })
        }
        return new Promise<unknown[]>((resolve) => {
          resolveReopenList = resolve
        })
      }
      if (command === "host_plugins_client_html") {
        const html = `<p>html-${htmlVersion}-gen-${currentActivationGeneration}</p>`
        htmlFetches.push(html)
        return html
      }
      return { ok: true }
    })
    mockTransportRef.current = {
      isDesktop: () => false,
      call: callSpy as Transport["call"],
      subscribe: vi.fn(
        async (event: string, cb: (payload: unknown) => void) => {
          const set = listeners.get(event) ?? new Set()
          set.add(cb)
          listeners.set(event, set)
          return () => {
            listeners.get(event)?.delete(cb)
          }
        }
      ) as Transport["subscribe"],
    }

    // 1. Mount panel with gen:2.
    const view1 = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.pre-detach"
          title="Pre-Detach Surface"
          context={{ type: "workspacePanel", id: "main", folderId: 3 }}
        />
      )
    )
    const iframe1 = (await view1.findByTitle(
      "Pre-Detach Surface"
    )) as HTMLIFrameElement
    await waitFor(() => {
      expect(iframe1.getAttribute("srcdoc")).toContain("html-v1-gen-2")
    })

    // 2. Trigger an in-flight host_plugins_list BEFORE unmounting.
    act(() => {
      for (const cb of listeners.get("host-plugins://changed") ?? []) {
        cb(undefined)
      }
    })
    await waitFor(() => {
      expect(resolvePreDetachList).not.toBeNull()
    })

    // 3. Unmount the last panel while request #2 is still in flight.
    view1.unmount()

    // 4. Resolve the stale pre-detach gen:2 response while unsubscribed -> MUST be discarded!
    await act(async () => {
      resolvePreDetachList!([makePlugin(2)])
      await Promise.resolve()
      await Promise.resolve()
    })

    // 5. Reinstall to gen:5 and reopen panel: MUST still await fresh list #3 (no iframe, no old HTML)!
    currentActivationGeneration = 5
    htmlVersion = "v2"
    const fetchesBeforeReopen = htmlFetches.length
    const view2 = render(
      withIntl(
        <HostPluginSurface
          pluginId="acme.pre-detach"
          title="Pre-Detach Surface"
          context={{ type: "workspacePanel", id: "main", folderId: 3 }}
        />
      )
    )
    await waitFor(() => {
      expect(resolveReopenList).not.toBeNull()
    })
    expect(view2.container.querySelector("iframe")).toBeNull()
    expect(htmlFetches.length).toBe(fetchesBeforeReopen)

    // 6. Fresh list #3 (gen:5) resolves -> mounts gen:5 HTML v2.
    await act(async () => {
      resolveReopenList!([makePlugin(5)])
      await Promise.resolve()
    })
    await waitFor(() => {
      const iframe2 = view2.getByTitle(
        "Pre-Detach Surface"
      ) as HTMLIFrameElement
      expect(iframe2.getAttribute("srcdoc")).toContain("html-v2-gen-5")
    })
    expect(htmlFetches.length).toBe(fetchesBeforeReopen + 1)
    expect(htmlFetches[htmlFetches.length - 1]).toBe("<p>html-v2-gen-5</p>")
  })
})
