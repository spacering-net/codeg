/**
 * The Shell's end of the Shell ↔ App contract (protocol §12): the App in the
 * frame asks for a `MessagePort` with `codeg-relay-hello`, then opens
 * WebSockets and sends uploads over it, which this bridge maps onto the
 * tunnel. Everything else the App does is plain HTTP through the worker.
 * The Shell uses the same port to ask the App to open a conversation
 * (`{type: "open-conversation", conversationId}`, after a click on a push
 * notification) and to tell it the tunnel is back (`{type: "tunnel-ready"}`,
 * see `announceTunnelReady`).
 *
 * Long HTTP calls (`http`): browsers stop a service worker whose fetch event
 * stays unsettled for about 5 minutes (Chromium's per-event timeout,
 * Firefox's extended idle timeout), taking every exchange it carries with
 * it, and the App has calls that legitimately run for 10–30 minutes. Such a
 * call is sent over the port instead: the bridge sends it through the tunnel
 * from this page, which no browser limits that way, and answers with the
 * whole response (JSON documents, bounded by `HTTP_MAX_RESPONSE`). The
 * request has no deadline here: the App's own timeout cancels it
 * (`http-cancel`), which resets the tunnel stream so the Host stops too.
 * Nor does a request outlive the App document that sent it: the App cancels
 * its requests on `pagehide`, and the bridge drops a port (cancelling its
 * requests) when the port reports itself closed, when the frame has loaded
 * a document other than the one that said hello, and on a new hello.
 *
 * The Shell ships with the relay and the App with the Host, so either may be
 * newer. The hello-ack lists what this Shell understands beyond contract
 * version 1 (`features`); an App uses `http` only when it is listed, and an
 * App that knows nothing of it ignores both the list and `tunnel-ready`.
 */
import { SHELL_UPLOAD_MAX_FILE, SW_MAX_REQUEST_BODY } from "../proto/wire.ts"
import { isForwardableStatus, setHeaderPair } from "../sw/body.ts"
import { isObjectWithType, type PortLike } from "../sw/protocol.ts"
import type {
  TunnelRequest,
  TunnelResponse,
  TunnelSocket,
  UploadRequest,
  UploadResult,
} from "../tunnel/client.ts"

/** The App frame's name; its suffix is the contract version. */
export const APP_FRAME_NAME = "codeg-relay-app/1"

const CONTRACT_VERSION = 1

/**
 * Optional capabilities announced in the hello-ack:
 * - `http`: the App may send HTTP requests over the port (`http`,
 *   `http-cancel` → `http-done` / `http-error`).
 * - `tunnel-ready`: the Shell posts `{type: "tunnel-ready"}` whenever its
 *   tunnel is (again) ready, so the App reconnects its sockets at once.
 * - `locale`: the App posts `{type: "locale", locale}` (`en`, `zh-CN`, …)
 *   with the language it is shown in, so the Shell's own screens use it too.
 */
export const SHELL_FEATURES: readonly string[] = [
  "http",
  "tunnel-ready",
  "locale",
]

/** Largest response body an `http` request is answered with. */
export const HTTP_MAX_RESPONSE = 64 * 1024 * 1024

export interface BridgeTunnel {
  readonly hostVersion: string
  readonly hostName: string
  openWebSocket(path: string, query: string, protocols: string[]): TunnelSocket
  upload(req: UploadRequest): Promise<UploadResult>
  fetch(req: TunnelRequest): Promise<TunnelResponse>
}

/** The parts of a window `MessageEvent` the bridge looks at. */
export interface WindowMessage {
  source: unknown
  origin: string
  data: unknown
  ports: readonly PortLike[]
}

export interface BridgeOptions {
  /** This page's origin; the App is same-origin. */
  origin: string
  /** The current App frame's window, or null without a frame. */
  frameWindow(): unknown
  /** The tunnel to use, or null while there is none. */
  tunnel(): BridgeTunnel | null
  /** What the hello is answered with. */
  hostInfo(): { hostVersion: string; hostName: string }
  /** The computer the tunnel is connected to, or null while there is none. */
  hostId(): string | null
  /** The App said which language it is shown in (unchecked). */
  onLocale?(locale: string): void
}

type UploadErrorCode = "too_large" | "tunnel" | "aborted"
type HttpErrorCode = "too_large" | "tunnel"

const HTTP_METHOD = /^[A-Za-z]{1,16}$/

/** The whole response of an `http` request. */
interface HttpResult {
  status: number
  headers: [string, string][]
  body: ArrayBuffer | null
}

class HttpFailure extends Error {
  readonly code: HttpErrorCode

  constructor(code: HttpErrorCode, message: string) {
    super(message)
    this.name = "HttpFailure"
    this.code = code
  }
}

function singleChunk(bytes: ArrayBuffer): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new Uint8Array(bytes))
      controller.close()
    },
  })
}

/** Reads a response body to its end, refusing more than `limit` bytes. */
async function readAll(
  body: ReadableStream<Uint8Array>,
  limit: number
): Promise<ArrayBuffer> {
  const reader = body.getReader()
  const chunks: Uint8Array[] = []
  let total = 0
  for (;;) {
    const { done, value } = await reader.read()
    if (done) break
    total += value.byteLength
    if (total > limit) {
      reader.cancel().catch(() => undefined)
      throw new HttpFailure("tunnel", "The response is too large")
    }
    chunks.push(value)
  }
  const out = new ArrayBuffer(total)
  const view = new Uint8Array(out)
  let offset = 0
  for (const chunk of chunks) {
    view.set(chunk, offset)
    offset += chunk.byteLength
  }
  return out
}

async function fetchWhole(
  tunnel: BridgeTunnel,
  request: TunnelRequest,
  limit: number
): Promise<HttpResult> {
  const response = await tunnel.fetch(request)
  if (!isForwardableStatus(response.status)) {
    response.body?.cancel().catch(() => undefined)
    throw new HttpFailure("tunnel", "Malformed response from the computer")
  }
  const body = response.body ? await readAll(response.body, limit) : null
  return { status: response.status, headers: response.headers, body }
}

function uploadErrorCode(err: unknown): UploadErrorCode {
  if (typeof err !== "object" || err === null) return "tunnel"
  const code = (err as { code?: unknown }).code
  return code === "too_large" || code === "aborted" ? code : "tunnel"
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

function isArrayBuffer(value: unknown): value is ArrayBuffer {
  return Object.prototype.toString.call(value) === "[object ArrayBuffer]"
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((v) => typeof v === "string")
}

function isPairList(value: unknown): value is [string, string][] {
  return (
    Array.isArray(value) &&
    value.every(
      (p) =>
        Array.isArray(p) &&
        p.length === 2 &&
        typeof p[0] === "string" &&
        typeof p[1] === "string"
    )
  )
}

function isFileLike(value: unknown): value is File {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as Blob).size === "number" &&
    typeof (value as Blob).slice === "function"
  )
}

function isUploadFiles(
  value: unknown
): value is { field: string; file: File }[] {
  return (
    Array.isArray(value) &&
    value.every(
      (f) =>
        typeof f === "object" &&
        f !== null &&
        typeof (f as { field?: unknown }).field === "string" &&
        isFileLike((f as { file?: unknown }).file)
    )
  )
}

interface SocketEntry {
  socket: TunnelSocket
  accepted: boolean
}

function detach(socket: TunnelSocket): void {
  socket.onaccept = null
  socket.onreject = null
  socket.onmessage = null
  socket.onclose = null
}

/** One App document's port: its sockets and uploads. */
class PortSession {
  private readonly port: PortLike
  private readonly options: BridgeOptions
  /** The App document that said hello (null if it could not be read). */
  readonly document: unknown
  private readonly sockets = new Map<string, SocketEntry>()
  private readonly uploads = new Map<string, AbortController>()
  private readonly requests = new Map<string, AbortController>()
  private disposed = false

  constructor(
    port: PortLike,
    options: BridgeOptions,
    document: unknown,
    onClosed: (session: PortSession) => void
  ) {
    this.port = port
    this.options = options
    this.document = document
    port.onmessage = (event: MessageEvent) => this.receive(event.data)
    // Browsers that have the port `close` event fire it when the App's end
    // goes away with its document.
    const target = port as {
      addEventListener?: (type: string, listener: () => void) => void
    }
    target.addEventListener?.("close", () => onClosed(this))
  }

  private post(message: unknown, transfer: Transferable[] = []): void {
    if (this.disposed) return
    try {
      this.port.postMessage(message, transfer)
    } catch {
      // The App's document is gone.
    }
  }

  private receive(data: unknown): void {
    if (this.disposed || !isObjectWithType(data)) return
    if (data.type === "locale") {
      if (typeof data.locale === "string") this.options.onLocale?.(data.locale)
      return
    }
    const id = data.id
    if (typeof id !== "string") return
    switch (data.type) {
      case "ws-open":
        this.wsOpen(id, data.path, data.query, data.protocols)
        return
      case "ws-send":
        this.wsSend(id, data.data)
        return
      case "ws-close":
        this.wsClose(id, data.code, data.reason)
        return
      case "upload":
        this.upload(id, data.path, data.fields, data.files)
        return
      case "upload-cancel":
        this.uploadCancel(id)
        return
      case "http":
        this.http(id, data)
        return
      case "http-cancel":
        this.httpCancel(id)
        return
      default:
        return
    }
  }

  /** A socket that cannot be opened fails like a browser's: error, 1006. */
  private failSocket(id: string): void {
    this.post({ type: "ws-error", id })
    this.post({
      type: "ws-close",
      id,
      code: 1006,
      reason: "",
      wasClean: false,
    })
  }

  private wsOpen(
    id: string,
    path: unknown,
    query: unknown,
    protocols: unknown
  ): void {
    if (this.sockets.has(id)) return
    if (typeof path !== "string" || typeof query !== "string") {
      this.failSocket(id)
      return
    }
    const list = protocols === undefined ? [] : protocols
    if (!isStringArray(list)) {
      this.failSocket(id)
      return
    }
    const tunnel = this.options.tunnel()
    if (!tunnel) {
      this.failSocket(id)
      return
    }
    let socket: TunnelSocket
    try {
      // The App sends the query without `?`; tolerate one anyway.
      socket = tunnel.openWebSocket(path, query.replace(/^\?/, ""), list)
    } catch {
      this.failSocket(id)
      return
    }
    const entry: SocketEntry = { socket, accepted: false }
    this.sockets.set(id, entry)
    const current = () => this.sockets.get(id) === entry

    socket.onaccept = (protocol) => {
      if (!current()) return
      entry.accepted = true
      this.post({ type: "ws-accept", id, protocol: protocol ?? null })
    }
    socket.onreject = (status) => {
      if (!current()) return
      this.sockets.delete(id)
      detach(socket)
      this.post({ type: "ws-reject", id, status })
    }
    socket.onmessage = (data) => {
      if (!current()) return
      if (typeof data === "string") {
        this.post({ type: "ws-message", id, data })
      } else {
        this.post({ type: "ws-message", id, data }, [data])
      }
    }
    socket.onclose = (code, reason, wasClean) => {
      if (!current()) return
      this.sockets.delete(id)
      detach(socket)
      if (!entry.accepted) {
        this.failSocket(id)
        return
      }
      if (!wasClean) this.post({ type: "ws-error", id })
      this.post({ type: "ws-close", id, code, reason, wasClean })
    }
  }

  private wsSend(id: string, data: unknown): void {
    const entry = this.sockets.get(id)
    if (!entry || !entry.accepted) return
    if (typeof data !== "string" && !isArrayBuffer(data)) return
    try {
      entry.socket.send(data)
    } catch {
      // Closing already; the close is reported on its own.
    }
  }

  private wsClose(id: string, code: unknown, reason: unknown): void {
    const entry = this.sockets.get(id)
    if (!entry) return
    const closeCode = typeof code === "number" ? code : 1000
    const closeReason = typeof reason === "string" ? reason : ""
    if (!entry.accepted) {
      // The App already failed this socket itself; just drop the stream.
      this.sockets.delete(id)
      detach(entry.socket)
    }
    try {
      entry.socket.close(closeCode, closeReason)
    } catch {
      // Already gone.
    }
  }

  private upload(
    id: string,
    path: unknown,
    fields: unknown,
    files: unknown
  ): void {
    if (this.uploads.has(id)) return
    const fail = (code: UploadErrorCode, message: string) =>
      this.post({ type: "upload-error", id, code, message })
    if (
      typeof path !== "string" ||
      !isPairList(fields) ||
      !isUploadFiles(files)
    ) {
      fail("tunnel", "Malformed upload request")
      return
    }
    // Refused before anything is sent (protocol §12).
    const tooBig = files.find(({ file }) => file.size > SHELL_UPLOAD_MAX_FILE)
    if (tooBig) {
      fail("too_large", `${tooBig.file.name} is larger than the relay allows`)
      return
    }
    const tunnel = this.options.tunnel()
    if (!tunnel) {
      fail("tunnel", "Not connected")
      return
    }
    const controller = new AbortController()
    this.uploads.set(id, controller)
    const current = () => this.uploads.get(id) === controller
    let result: Promise<UploadResult>
    try {
      result = tunnel.upload({
        path,
        fields,
        files,
        signal: controller.signal,
        onProgress: (sent, total) => {
          if (current()) this.post({ type: "upload-progress", id, sent, total })
        },
      })
    } catch (err) {
      this.uploads.delete(id)
      fail(uploadErrorCode(err), errorMessage(err))
      return
    }
    result.then(
      (res) => {
        if (!current()) return
        this.uploads.delete(id)
        this.post({
          type: "upload-done",
          id,
          status: res.status,
          headers: res.headers,
          body: res.body,
        })
      },
      (err: unknown) => {
        if (!current()) return
        this.uploads.delete(id)
        fail(uploadErrorCode(err), errorMessage(err))
      }
    )
  }

  private uploadCancel(id: string): void {
    const controller = this.uploads.get(id)
    if (!controller) return
    // The App settled the upload itself when it cancelled.
    this.uploads.delete(id)
    controller.abort()
  }

  private http(id: string, data: Record<string, unknown>): void {
    if (this.requests.has(id)) return
    const fail = (code: HttpErrorCode, message: string) =>
      this.post({ type: "http-error", id, code, message })
    const { method, path, query, headers, body } = data
    if (
      typeof method !== "string" ||
      !HTTP_METHOD.test(method) ||
      typeof path !== "string" ||
      !path.startsWith("/") ||
      typeof query !== "string" ||
      !isPairList(headers) ||
      (body !== null && body !== undefined && !isArrayBuffer(body))
    ) {
      fail("tunnel", "Malformed request")
      return
    }
    const bytes = isArrayBuffer(body) && body.byteLength > 0 ? body : null
    // The same bound as a request through the worker.
    if (bytes && bytes.byteLength > SW_MAX_REQUEST_BODY) {
      fail("too_large", "The request body is larger than the relay allows")
      return
    }
    const tunnel = this.options.tunnel()
    if (!tunnel) {
      fail("tunnel", "Not connected")
      return
    }
    const controller = new AbortController()
    this.requests.set(id, controller)
    const current = () => this.requests.get(id) === controller
    let pairs = headers.filter(([name]) => name.toLowerCase() !== "host")
    pairs = bytes
      ? setHeaderPair(pairs, "content-length", String(bytes.byteLength))
      : pairs.filter(([name]) => name.toLowerCase() !== "content-length")
    const result = fetchWhole(
      tunnel,
      {
        method: method.toUpperCase(),
        path,
        query: query.replace(/^\?/, ""),
        headers: pairs,
        body: bytes ? singleChunk(bytes) : null,
        signal: controller.signal,
      },
      HTTP_MAX_RESPONSE
    )
    result.then(
      (res) => {
        if (!current()) return
        this.requests.delete(id)
        this.post(
          {
            type: "http-done",
            id,
            status: res.status,
            headers: res.headers,
            body: res.body,
          },
          res.body ? [res.body] : []
        )
      },
      (err: unknown) => {
        if (!current()) return
        this.requests.delete(id)
        fail(
          err instanceof HttpFailure ? err.code : "tunnel",
          errorMessage(err)
        )
      }
    )
  }

  private httpCancel(id: string): void {
    const controller = this.requests.get(id)
    if (!controller) return
    // The App settled the request itself when it gave up.
    this.requests.delete(id)
    controller.abort()
  }

  /** Tells the App the tunnel is (again) ready. */
  tunnelReady(): void {
    this.post({ type: "tunnel-ready" })
  }

  /** Asks the App to open one of its conversations. */
  openConversation(conversationId: number): void {
    this.post({ type: "open-conversation", conversationId })
  }

  /**
   * The tunnel is gone: every socket reports a lost connection (the App's
   * own reconnect logic reopens them after the Shell resumes) and every
   * upload fails.
   */
  tunnelLost(): void {
    for (const [id, entry] of [...this.sockets]) {
      this.sockets.delete(id)
      detach(entry.socket)
      if (entry.accepted) {
        this.post({
          type: "ws-close",
          id,
          code: 1006,
          reason: "",
          wasClean: false,
        })
      } else {
        this.failSocket(id)
      }
    }
    for (const [id, controller] of [...this.uploads]) {
      this.uploads.delete(id)
      controller.abort()
      this.post({
        type: "upload-error",
        id,
        code: "tunnel",
        message: "The connection to the computer was lost",
      })
    }
    for (const [id, controller] of [...this.requests]) {
      this.requests.delete(id)
      controller.abort()
      this.post({
        type: "http-error",
        id,
        code: "tunnel",
        message: "The connection to the computer was lost",
      })
    }
  }

  /**
   * The Shell page is going away (or into the back/forward cache): the
   * requests in flight are cancelled in the tunnel and failed to the App.
   * Sockets are left alone; they end with the tunnel.
   */
  abortRequests(): void {
    for (const [id, controller] of [...this.requests]) {
      this.requests.delete(id)
      controller.abort()
      this.post({
        type: "http-error",
        id,
        code: "tunnel",
        message: "The relay page went away",
      })
    }
  }

  /** The App document went away (reload, new frame): drop everything. */
  dispose(): void {
    if (this.disposed) return
    for (const entry of this.sockets.values()) {
      detach(entry.socket)
      try {
        entry.socket.close(1001, "")
      } catch {
        // Already gone.
      }
    }
    this.sockets.clear()
    for (const controller of this.uploads.values()) controller.abort()
    this.uploads.clear()
    for (const controller of this.requests.values()) controller.abort()
    this.requests.clear()
    this.disposed = true
    this.port.onmessage = null
    ;(this.port as { close?: () => void }).close?.()
  }
}

interface OpenRequest {
  hostId: string
  conversationId: number
}

/** The document of the App frame's window, or null if it cannot be read. */
function frameDocument(frame: unknown): unknown {
  try {
    return (frame as { document?: unknown }).document ?? null
  } catch {
    // Cross-origin (the frame navigated away from the App).
    return null
  }
}

/** The App frame's element, to hear its `load` events. */
function frameElement(frame: unknown): EventTarget | null {
  try {
    const element = (frame as { frameElement?: unknown }).frameElement
    return element &&
      typeof (element as EventTarget).addEventListener === "function"
      ? (element as EventTarget)
      : null
  } catch {
    return null
  }
}

/** The bridge `announceTunnelReady` speaks through (the newest one). */
let activeBridge: AppBridge | null = null

function setActiveBridge(bridge: AppBridge): void {
  activeBridge = bridge
}

/**
 * Tells the App in the frame that the tunnel is (again) ready, so it
 * reconnects its WebSockets now rather than at the end of its backoff (up to
 * 32 s). Called on every tunnel ready, the first included; a no-op while no
 * App document holds a port (a frame created on this ready has not said
 * hello yet, and connects by itself).
 */
export function announceTunnelReady(): void {
  activeBridge?.announceTunnelReady()
}

export class AppBridge {
  private readonly options: BridgeOptions
  private session: PortSession | null = null
  /** An "open conversation" waiting for an App document to say hello. */
  private pendingOpen: OpenRequest | null = null
  /** The frame element whose `load` events are watched. */
  private watched: EventTarget | null = null
  private readonly onFrameLoad = () => this.checkFrameDocument()

  constructor(options: BridgeOptions) {
    this.options = options
    // One Shell page has one bridge; the newest wins (tests make several).
    setActiveBridge(this)
  }

  /**
   * Handles a window message if it is the App's hello; returns whether it
   * was. Only the current frame's window on this origin is answered, so no
   * other document (another tab, an embedded page of the App) gets a port.
   */
  handleWindowMessage(event: WindowMessage): boolean {
    if (event.origin !== this.options.origin) return false
    const frame = this.options.frameWindow()
    if (!frame || event.source !== frame) return false
    const data = event.data
    if (!isObjectWithType(data) || data.type !== "codeg-relay-hello") {
      return false
    }
    if (data.v !== CONTRACT_VERSION) return false
    const port = event.ports[0]
    if (!port) return false
    // A new hello means a new App document in the frame (it reloaded): the
    // old one's sockets and uploads end with it.
    this.session?.dispose()
    this.session = new PortSession(
      port,
      this.options,
      frameDocument(frame),
      (session) => this.release(session)
    )
    this.watchFrame(frame)
    const info = this.options.hostInfo()
    try {
      port.postMessage({
        type: "hello-ack",
        v: CONTRACT_VERSION,
        hostVersion: info.hostVersion,
        hostName: info.hostName,
        features: [...SHELL_FEATURES],
      })
    } catch {
      // The frame went away meanwhile.
    }
    this.forwardOpen()
    return true
  }

  /**
   * Asks the App to open conversation `conversationId` of computer `hostId`
   * (a click on a push notification). Kept until an App document has said
   * hello and the tunnel is connected (on a cold start the frame is created
   * only after the tunnel is ready; a backgrounded page may be reconnecting
   * when the notification is tapped), so a request sent earlier is not
   * lost; a newer request replaces a waiting one. Dropped if, when it is
   * due, the tunnel is connected to another computer: conversation ids are
   * local to each computer, and the worker's idea of this origin's computer
   * may lag behind a pairing.
   */
  requestOpenConversation(hostId: string, conversationId: number): void {
    if (hostId === "") return
    if (!Number.isSafeInteger(conversationId) || conversationId <= 0) return
    this.pendingOpen = { hostId, conversationId }
    this.forwardOpen()
  }

  /** The tunnel is (again) connected: a waiting open request is due. */
  tunnelReady(): void {
    this.forwardOpen()
  }

  private forwardOpen(): void {
    const session = this.session
    const request = this.pendingOpen
    if (!session || !request) return
    const connected = this.options.hostId()
    // Not connected yet: wait for `tunnelReady`.
    if (connected === null) return
    this.pendingOpen = null
    if (request.hostId !== connected) return
    session.openConversation(request.conversationId)
  }

  /** See the module-level `announceTunnelReady`. */
  announceTunnelReady(): void {
    this.session?.tunnelReady()
  }

  /** Reports the tunnel's loss to the App (see `PortSession.tunnelLost`). */
  tunnelLost(): void {
    this.session?.tunnelLost()
  }

  /** Drops the current App document's port (the frame is replaced). */
  reset(): void {
    this.session?.dispose()
    this.session = null
  }

  /**
   * The Shell page is going away: cancels the App's requests in flight
   * over the port (see `PortSession.abortRequests`).
   */
  abortRequests(): void {
    this.session?.abortRequests()
  }

  private release(session: PortSession): void {
    if (this.session !== session) return
    session.dispose()
    this.session = null
  }

  // The frame navigated without a new hello (to a page that is not the App,
  // or the App's document unloaded for good): its port is dead and its
  // requests would otherwise run on in the Host. A reload says hello again,
  // which replaces the session by itself.
  private watchFrame(frame: unknown): void {
    const element = frameElement(frame)
    if (!element || element === this.watched) return
    this.watched?.removeEventListener("load", this.onFrameLoad)
    this.watched = element
    element.addEventListener("load", this.onFrameLoad)
  }

  private checkFrameDocument(): void {
    const session = this.session
    if (!session) return
    const frame = this.options.frameWindow()
    const document = frame ? frameDocument(frame) : null
    if (document !== session.document) this.release(session)
  }
}
