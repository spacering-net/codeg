/**
 * The Device end of a tunnel (protocol §10): frames inside Noise transport
 * messages, Device-opened streams for HTTP exchanges and WebSockets, credit
 * based flow control, heartbeats and rekeying.
 *
 * Flow control follows the Host's bookkeeping exactly, because both ends
 * must agree on every window:
 * - A sender takes `n` from the stream and the connection window when it
 *   queues a DATA frame and gets it back through `CREDIT`.
 * - A receiver credits each DATA frame once it is consumed: HTTP response
 *   bodies when the reader pulls the chunk (that is the backpressure the
 *   service worker relies on), everything else on arrival.
 * - A `RESET` (from either side) ends the stream's accounting at once: the
 *   sender restores whatever was still outstanding, the receiver stops
 *   crediting, and frames racing the reset are dropped (`DATA` is still
 *   credited, the Host ignores that credit).
 * - After a normal release late `CREDIT`s still restore the connection
 *   window, up to what the stream had outstanding.
 */
import {
  concatBytes,
  hexEncode,
  randomBytes,
  utf8Decode,
  utf8Encode,
} from "../proto/bytes.ts"
import {
  creditFrame,
  ctrlFrame,
  dataFrame,
  decodeCredit,
  decodeFrame,
  encodeFrame,
  Flags,
  httpOpenFrame,
  Op,
  parseCtrl,
  parseRespOpen,
  parseWsAccept,
  parseWsClose,
  parseWsReject,
  pingFrame,
  pongFrame,
  rekeyFrame,
  resetFrame,
  WS_PATHS,
  wsCloseFrame,
  wsOpenFrame,
  type CtrlMessage,
  type Frame,
  type HeaderList,
} from "../proto/frame.ts"
import {
  DEVICE_IDLE_VISIBLE_MS,
  DEVICE_PING_VISIBLE_MS,
} from "../proto/index.ts"
import type { NoiseTransport } from "../proto/noise.ts"
import {
  CloseCode,
  CONN_WINDOW,
  CREDIT_STALL_TIMEOUT_MS,
  MAX_FRAME_PAYLOAD,
  MAX_REASSEMBLY,
  MAX_STREAMS,
  MAX_WS_MESSAGE,
  REKEY_AFTER_BYTES,
  REKEY_AFTER_MS,
  SHELL_UPLOAD_MAX_FILE,
  SHELL_UPLOAD_SLICE,
  STREAM_WINDOW,
  TUNNEL_IDLE_TIMEOUT_MS,
  TUNNEL_PING_INTERVAL_MS,
} from "../proto/wire.ts"
import { updateHostRelays } from "../store/devices.ts"

export type Ctrl = CtrlMessage

/** The socket under the tunnel: a relay connection past `accepted`. */
export interface TunnelLink {
  send(bytes: Uint8Array): void
  close(code: number, reason: string): void
  /** Delivers every message (buffered ones first) and the close, once. */
  attach(
    onMessage: (bytes: Uint8Array) => void,
    onClose: (code: number, reason: string) => void
  ): void
}

export interface TunnelRequest {
  method: string
  /** Starts with `/`. */
  path: string
  /** Without the leading `?`; may be empty. */
  query: string
  headers: [string, string][]
  body: ReadableStream<Uint8Array> | null
  /** Aborting rejects the fetch (or fails its body) and resets the stream. */
  signal?: AbortSignal
}

export interface TunnelResponse {
  status: number
  headers: [string, string][]
  /** `null` for HEAD, 204, 205, 304 and responses sent with FIN. */
  body: ReadableStream<Uint8Array> | null
}

export interface UploadRequest {
  /** May carry a `?query`. */
  path: string
  fields: [string, string][]
  files: { field: string; file: File }[]
  onProgress: (sent: number, total: number) => void
  signal: AbortSignal
}

export interface UploadResult {
  status: number
  headers: [string, string][]
  body: string
}

/**
 * A WebSocket bridged through the tunnel. Exactly one of `onreject` or
 * `onclose` ends a socket that was never accepted; after `onaccept` the end
 * is always `onclose`.
 */
export interface TunnelSocket {
  protocol: string | null
  send(data: string | ArrayBuffer): void
  close(code: number, reason: string): void
  onaccept: ((protocol: string | null) => void) | null
  onreject: ((status: number) => void) | null
  onmessage: ((data: string | ArrayBuffer) => void) | null
  onclose: ((code: number, reason: string, wasClean: boolean) => void) | null
}

export type TunnelErrorCode =
  | "closed"
  | "reset"
  | "timeout"
  | "too_large"
  | "bad_request"

export class TunnelError extends Error {
  readonly code: TunnelErrorCode
  /** For `closed`: the close code of the tunnel. */
  readonly closeCode: number | null

  constructor(code: TunnelErrorCode, message?: string, closeCode?: number) {
    super(message ? `${code}: ${message}` : code)
    this.name = "TunnelError"
    this.code = code
    this.closeCode = closeCode ?? null
  }
}

/** The `upload-error` codes of the Shell ↔ App contract (protocol §12). */
export type UploadErrorCode = "too_large" | "tunnel" | "aborted"

export class UploadError extends Error {
  readonly code: UploadErrorCode

  constructor(code: UploadErrorCode, message?: string) {
    super(message ? `${code}: ${message}` : code)
    this.name = "UploadError"
    this.code = code
  }
}

/** A frame the protocol does not allow: the tunnel closes with `closeCode`. */
class Violation extends Error {
  readonly closeCode: number

  constructor(message: string, closeCode: number = CloseCode.PROTOCOL) {
    super(message)
    this.name = "Violation"
    this.closeCode = closeCode
  }
}

export interface TunnelTimings {
  /** PING cadence and idle timeout while the page is hidden: background
   *  timers are throttled, so these stay as loose as the Host's. */
  pingIntervalMs?: number
  idleTimeoutMs?: number
  /** The same while the page is visible, to notice a dead link sooner. */
  visiblePingIntervalMs?: number
  visibleIdleTimeoutMs?: number
  /** How long a probe PING waits for any frame before the tunnel closes. */
  probeTimeoutMs?: number
  creditStallTimeoutMs?: number
  /** How long a closing WebSocket waits for the Host's `WS_CLOSE`. */
  wsCloseTimeoutMs?: number
  rekeyAfterBytes?: number
  rekeyAfterMs?: number
  /** Streams open at once; further opens wait for one to be released. */
  maxStreams?: number
}

export interface TunnelOptions extends TunnelTimings {
  hostId: string
  /** From msg2; replaced by CTRL `ready`. */
  hostVersion: string
  buildId: string
  hostName: string
  /** Whether the page is visible as the tunnel starts (default true). */
  visible?: boolean
  /**
   * Internal (client.ts): runs once when the tunnel ends, before `onclose`.
   * `dropped`: it was ready and ended other than by `close()`/`abort()`.
   */
  onEnd?: (dropped: boolean) => void
}

const EMPTY = new Uint8Array(0)
/** A probe PING must see some frame back within this long. */
const PROBE_TIMEOUT_MS = 5_000
const WS_CLOSE_TIMEOUT_MS = 10_000
/** Upload responses are small JSON documents; anything bigger is a bug. */
const MAX_UPLOAD_RESPONSE = 8 * 1024 * 1024
/** CTRL messages held before `ready` (the state machine expects ≤ 3). */
const MAX_PENDING_CTRL = 16
/** Released stream ids remembered for frames racing the release. */
const MAX_RELEASED = 4096
const MAX_STREAM_ID = 0xffffffff
/** A WebSocket close reason is at most 123 bytes of UTF-8. */
const MAX_CLOSE_REASON = 123

type Timer = ReturnType<typeof setTimeout>

interface HttpHandlers {
  head(status: number, headers: HeaderList, fin: boolean): void
  data(payload: Uint8Array, fin: boolean): void
  fail(err: TunnelError): void
  /** We reset the stream: stop reading the request body (if any). */
  stopRequest(): void
}

interface StreamBase {
  id: number
  /** Our send window; taken when DATA is queued, so queued DATA fits. */
  sendWindow: number
  /** Frames waiting for the writer, in stream order. */
  out: Frame[]
  scheduled: boolean
  /** The `HTTP_OPEN`/`WS_OPEN` left the queue (the Host knows the id). */
  openSent: boolean
  /** DATA received and not credited yet. */
  recvOutstanding: number
  /** Reset: nothing more is credited (the sender restored its window). */
  noCredit: boolean
  released: boolean
}

interface HttpStream extends StreamBase {
  kind: "http"
  finQueued: boolean
  finSent: boolean
  recvState: "head" | "body" | "done"
  handlers: HttpHandlers
}

interface WsStream extends StreamBase {
  kind: "ws"
  socket: Socket
  state: "opening" | "open" | "closing" | "done"
  closeSent: boolean
  closeReceived: boolean
  partial: Uint8Array[] | null
  partialSize: number
  partialBinary: boolean
  sendChain: Promise<void>
  closeTimer: Timer | null
  /** `onclose`/`onreject` already ran. */
  notified: boolean
}

type Stream = HttpStream | WsStream

interface Released {
  /** Our DATA bytes the Host had not credited yet (normal release). */
  outstanding: number
  reset: boolean
}

interface CreditWaiter {
  st: Stream
  n: number
  resolve: () => void
  reject: (err: unknown) => void
  timer: Timer
}

/** A stream open waiting for a free slot (see `MAX_STREAMS`). */
interface PendingOpen {
  start(): void
  /** The tunnel closed while the open was still waiting. */
  fail(err: TunnelError): void
}

interface CtrlWaiter {
  resolve: (msg: CtrlMessage) => void
  reject: (err: unknown) => void
}

/** A consumer callback must never take the tunnel down with it. */
function safeCall(fn: () => void): void {
  try {
    fn()
  } catch (e) {
    console.error("[relay-shell] tunnel callback failed", e)
  }
}

function truncateReason(reason: string): string {
  let bytes = 0
  let out = ""
  for (const ch of reason) {
    const len = utf8Encode(ch).length
    if (bytes + len > MAX_CLOSE_REASON) break
    bytes += len
    out += ch
  }
  return out
}

function toBytes(chunk: unknown): Uint8Array {
  if (chunk instanceof Uint8Array) return chunk
  if (chunk instanceof ArrayBuffer) return new Uint8Array(chunk)
  if (ArrayBuffer.isView(chunk)) {
    return new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength)
  }
  throw new TunnelError("bad_request", "request body chunks must be bytes")
}

function splitPath(path: string): { path: string; query: string } {
  const q = path.indexOf("?")
  if (q < 0) return { path, query: "" }
  return { path: path.slice(0, q), query: path.slice(q + 1) }
}

/**
 * Whether a request asks the Host for a gzip body (§11): the App's scripts
 * and JSON are several times smaller that way, and every byte crosses the
 * relay. Not for a range (part of an encoded body is no part of the file),
 * not when the caller chose an encoding, and not where the browser cannot
 * decode one.
 */
function asksForGzip(headers: readonly [string, string][]): boolean {
  if (typeof DecompressionStream === "undefined") return false
  return !headers.some(([name]) => {
    const lower = name.toLowerCase()
    return lower === "range" || lower === "accept-encoding"
  })
}

function isGzipEncoded(headers: readonly [string, string][]): boolean {
  return headers.some(
    ([name, value]) =>
      name.toLowerCase() === "content-encoding" &&
      value.trim().toLowerCase() === "gzip"
  )
}

/** A response's headers once its gzip body is decoded. */
function decodedHeaders(headers: [string, string][]): [string, string][] {
  return headers.filter(([name]) => {
    const lower = name.toLowerCase()
    return lower !== "content-encoding" && lower !== "content-length"
  })
}

function stripQuestionMark(query: string): string {
  return query.startsWith("?") ? query.slice(1) : query
}

// ---------------------------------------------------------------------------
// multipart/form-data for upload().

/** Parts of a multipart body: literal bytes or a file read lazily. */
export type MultipartSegment = Uint8Array | Blob

/**
 * Quotes a name or filename like browsers do for `multipart/form-data`
 * (HTML: `"` → `%22`, CR → `%0D`, LF → `%0A`; everything else raw UTF-8).
 */
function escapeDispositionValue(value: string): string {
  return value.replace(/"/g, "%22").replace(/\r/g, "%0D").replace(/\n/g, "%0A")
}

/**
 * Builds the body: fields first, then files in order. `total` is the exact
 * byte length, which becomes `content-length` (the Host reserves upload
 * quota from it before reading).
 */
export function buildMultipart(
  fields: [string, string][],
  files: { field: string; file: File }[],
  boundary: string
): { segments: MultipartSegment[]; total: number } {
  const segments: MultipartSegment[] = []
  for (const [name, value] of fields) {
    const disposition = `form-data; name="${escapeDispositionValue(name)}"`
    const head = `--${boundary}\r\nContent-Disposition: ${disposition}\r\n\r\n`
    segments.push(utf8Encode(`${head}${value}\r\n`))
  }
  for (const { field, file } of files) {
    const name = escapeDispositionValue(field)
    const filename = escapeDispositionValue(file.name)
    const disposition = `form-data; name="${name}"; filename="${filename}"`
    const type = file.type || "application/octet-stream"
    const head =
      `--${boundary}\r\nContent-Disposition: ${disposition}\r\n` +
      `Content-Type: ${type}\r\n\r\n`
    segments.push(utf8Encode(head), file, utf8Encode("\r\n"))
  }
  segments.push(utf8Encode(`--${boundary}--\r\n`))
  let total = 0
  for (const s of segments) total += s instanceof Uint8Array ? s.length : s.size
  return { segments, total }
}

// ---------------------------------------------------------------------------
// Response bodies.

interface BodyController {
  stream: ReadableStream<Uint8Array>
  push(chunk: Uint8Array, fin: boolean): void
  fail(err: unknown): void
}

/**
 * A pull-driven body: a chunk is handed to the stream (and credited) only
 * when the consumer asks for one, so an unread body holds the Host back
 * after one stream window.
 */
function createBody(
  onConsumed: (n: number) => void,
  /** `discarded`: bytes that arrived but were never handed out. */
  onCancel: (discarded: number) => void
): BodyController {
  const queue: Uint8Array[] = []
  let ended = false
  let finished = false
  let controller: ReadableStreamDefaultController<Uint8Array> | null = null
  let wake: (() => void) | null = null

  // Moves at most one chunk (or the end) into the stream; true if it did.
  const deliver = (): boolean => {
    if (!controller || finished) return false
    const chunk = queue.shift()
    if (chunk) {
      controller.enqueue(chunk)
      onConsumed(chunk.length)
      if (ended && queue.length === 0) {
        finished = true
        controller.close()
      }
      return true
    }
    if (ended) {
      finished = true
      controller.close()
      return true
    }
    return false
  }

  const stream = new ReadableStream<Uint8Array>(
    {
      start(c) {
        controller = c
      },
      pull() {
        if (deliver()) return
        // Resolved only once something was enqueued (or the stream ended):
        // a pull that resolves empty is not called again by the stream.
        return new Promise<void>((resolve) => {
          wake = () => resolve()
        })
      },
      cancel() {
        finished = true
        let discarded = 0
        for (const chunk of queue) discarded += chunk.length
        queue.length = 0
        const w = wake
        wake = null
        if (w) w()
        onCancel(discarded)
      },
    },
    { highWaterMark: 0 }
  )

  return {
    stream,
    push(chunk, fin) {
      if (finished) {
        onConsumed(chunk.length)
        return
      }
      if (chunk.length > 0) queue.push(chunk)
      if (fin) ended = true
      if (wake && deliver()) {
        const w = wake
        wake = null
        w()
      }
    },
    fail(err) {
      if (finished) return
      finished = true
      queue.length = 0
      if (controller) controller.error(err)
      const w = wake
      wake = null
      if (w) w()
    },
  }
}

// ---------------------------------------------------------------------------
// WebSocket handle.

type SocketCloseHandler = (
  code: number,
  reason: string,
  wasClean: boolean
) => void

class Socket implements TunnelSocket {
  protocol: string | null = null
  onaccept: ((protocol: string | null) => void) | null = null
  onreject: ((status: number) => void) | null = null
  onmessage: ((data: string | ArrayBuffer) => void) | null = null
  onclose: SocketCloseHandler | null = null
  private readonly sendImpl: (data: string | ArrayBuffer | Uint8Array) => void
  private readonly closeImpl: (code: number, reason: string) => void

  constructor(
    sendImpl: (data: string | ArrayBuffer | Uint8Array) => void,
    closeImpl: (code: number, reason: string) => void
  ) {
    this.sendImpl = sendImpl
    this.closeImpl = closeImpl
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    this.sendImpl(data)
  }

  close(code: number, reason: string): void {
    this.closeImpl(code, reason)
  }
}

function fetchAbortedError(): TunnelError {
  return new TunnelError("reset", "request aborted")
}

function notOpenError(): Error {
  return new DOMException("WebSocket is not open", "InvalidStateError")
}

// ---------------------------------------------------------------------------

/**
 * One tunnel. `pair()`/`resume()` build it right after the Noise handshake
 * (so heartbeats run while the Host user decides) and hand it out once the
 * Host sent `ready`.
 */
export class Tunnel {
  onclose: ((info: { code: number; reason: string }) => void) | null = null
  oncontrol: ((msg: Ctrl) => void) | null = null

  private readonly link: TunnelLink
  private readonly transport: NoiseTransport
  private readonly hostId: string
  private info: { hostVersion: string; buildId: string; hostName: string }
  private state: "pending" | "ready" | "closed" = "pending"
  /** The link's close, held until the messages before it are read. */
  private linkClose: { code: number; reason: string } | null = null
  private closeInfo: { code: number; reason: string } | null = null

  private readonly hiddenPingMs: number
  private readonly hiddenIdleMs: number
  private readonly visiblePingMs: number
  private readonly visibleIdleMs: number
  private readonly probeTimeoutMs: number
  private readonly stallMs: number
  private readonly wsCloseTimeoutMs: number
  private readonly rekeyAfterBytes: number
  private readonly rekeyAfterMs: number
  private readonly maxStreams: number

  /** Every stream from its open until it is released: the Host's count. */
  private readonly streams = new Map<number, Stream>()
  private readonly released = new Map<number, Released>()
  private nextStreamId = 1
  private connSendWindow = CONN_WINDOW
  private connRecvOutstanding = 0
  private reassembly = 0
  private creditWaiters: CreditWaiter[] = []
  /** Opens waiting for a stream slot, in order. */
  private readonly openQueue: PendingOpen[] = []

  private readonly urgent: Frame[] = []
  private readonly schedule: Stream[] = []
  private pumping = false
  private readonly inbox: Uint8Array[] = []
  private reading = false

  private lastRecvAt = Date.now()
  private sentSinceRekey = 0
  private lastRekeyAt = Date.now()
  private rekeyQueued = false
  private pingTimer: ReturnType<typeof setInterval> | null = null
  private idleTimer: Timer | null = null
  private probeTimer: Timer | null = null
  private visible: boolean
  /** Silence before this instant does not count towards the idle timeout. */
  private idleSince = Date.now()
  /** `close()`/`abort()` ended it: not a lost connection. */
  private endedByCaller = false
  private onEnd: ((dropped: boolean) => void) | null

  private readonly pendingCtrl: CtrlMessage[] = []
  private ctrlWaiter: CtrlWaiter | null = null

  /** Internal: built by `pair()`/`resume()` after the handshake. */
  constructor(
    link: TunnelLink,
    transport: NoiseTransport,
    opts: TunnelOptions
  ) {
    this.link = link
    this.transport = transport
    this.hostId = opts.hostId
    this.info = {
      hostVersion: opts.hostVersion,
      buildId: opts.buildId,
      hostName: opts.hostName,
    }
    this.hiddenPingMs = opts.pingIntervalMs ?? TUNNEL_PING_INTERVAL_MS
    this.hiddenIdleMs = opts.idleTimeoutMs ?? TUNNEL_IDLE_TIMEOUT_MS
    this.visiblePingMs = opts.visiblePingIntervalMs ?? DEVICE_PING_VISIBLE_MS
    this.visibleIdleMs = opts.visibleIdleTimeoutMs ?? DEVICE_IDLE_VISIBLE_MS
    this.probeTimeoutMs = opts.probeTimeoutMs ?? PROBE_TIMEOUT_MS
    this.visible = opts.visible ?? true
    this.onEnd = opts.onEnd ?? null
    this.stallMs = opts.creditStallTimeoutMs ?? CREDIT_STALL_TIMEOUT_MS
    this.wsCloseTimeoutMs = opts.wsCloseTimeoutMs ?? WS_CLOSE_TIMEOUT_MS
    this.rekeyAfterBytes = opts.rekeyAfterBytes ?? REKEY_AFTER_BYTES
    this.rekeyAfterMs = opts.rekeyAfterMs ?? REKEY_AFTER_MS
    this.maxStreams = opts.maxStreams ?? MAX_STREAMS

    this.startPings()
    this.armIdle()
    link.attach(
      (bytes) => this.onWire(bytes),
      (code, reason) => this.onLinkClose(code, reason)
    )
  }

  get hostVersion(): string {
    return this.info.hostVersion
  }

  get buildId(): string {
    return this.info.buildId
  }

  get hostName(): string {
    return this.info.hostName
  }

  get isReady(): boolean {
    return this.state === "ready"
  }

  get isClosed(): boolean {
    return this.state === "closed"
  }

  // -------------------------------------------------------------------------
  // Handshake phase (used by client.ts).

  /** Internal: the next CTRL message received before `ready`. */
  nextControl(timeoutMs: number): Promise<CtrlMessage> {
    const queued = this.pendingCtrl.shift()
    if (queued) return Promise.resolve(queued)
    if (this.state === "closed") return Promise.reject(this.closedError())
    if (this.ctrlWaiter) {
      return Promise.reject(new Error("nextControl is already pending"))
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.ctrlWaiter = null
        reject(new TunnelError("timeout", "no message from the host"))
      }, timeoutMs)
      this.ctrlWaiter = {
        resolve: (msg) => {
          clearTimeout(timer)
          resolve(msg)
        },
        reject: (err) => {
          clearTimeout(timer)
          reject(err)
        },
      }
    })
  }

  /** Internal: the Host sent `ready`; streams may open from now on. */
  markReady(ready: { hostVersion: string; buildId: string; hostName: string }) {
    if (this.state !== "pending") return
    this.state = "ready"
    this.info = {
      hostVersion: ready.hostVersion,
      buildId: ready.buildId,
      hostName: ready.hostName,
    }
    // The Host skips push notifications for a device that is looking.
    this.sendPresence()
    const early = this.pendingCtrl.splice(0)
    if (early.length > 0) {
      // Give the caller a turn to install `oncontrol` first.
      setTimeout(() => {
        for (const msg of early) {
          if (this.state !== "ready") return
          try {
            this.handleReadyCtrl(msg)
          } catch (e) {
            this.teardown(CloseCode.PROTOCOL, String(e), true)
          }
        }
      }, 0)
    }
  }

  /** Internal: ends the tunnel without a `bye` (failed or losing attempts). */
  abort(code: number, reason: string): void {
    if (this.state !== "closed") this.endedByCaller = true
    this.teardown(code, reason, true)
  }

  /**
   * Internal (client.ts): the page became visible or hidden. Switches the
   * heartbeat cadence and, once ready, tells the Host (`presence`).
   */
  setVisible(visible: boolean): void {
    if (this.state === "closed" || visible === this.visible) return
    this.visible = visible
    // A hidden page's timers are throttled, so silence measured while it
    // was hidden says little: the new timeout counts from now, and a probe
    // checks the link at once when the page comes back.
    this.idleSince = Date.now()
    this.startPings()
    this.armIdle()
    if (!visible) this.cancelProbe()
    if (this.state === "ready") this.sendPresence()
  }

  /**
   * Internal (client.ts): sends a PING now; unless some frame arrives
   * within the probe timeout, the tunnel closes (4408) so that the caller
   * reconnects right away instead of waiting for the idle timeout.
   */
  probe(): void {
    if (this.state !== "ready" || this.probeTimer !== null) return
    this.sendUrgent(pingFrame())
    this.probeTimer = setTimeout(() => {
      this.probeTimer = null
      this.teardown(CloseCode.TIMEOUT, "the host did not answer a probe", true)
    }, this.probeTimeoutMs)
  }

  // -------------------------------------------------------------------------
  // Public API.

  /** Ends the tunnel: `bye{shutdown}`, then a normal close. */
  close(): void {
    if (this.state !== "closed") this.endedByCaller = true
    this.teardown(1000, "closed", true, "shutdown")
  }

  fetch(req: TunnelRequest): Promise<TunnelResponse> {
    if (this.state !== "ready") return Promise.reject(this.notReadyError())
    if (!req.path.startsWith("/")) {
      return Promise.reject(
        new TunnelError("bad_request", "path must start with /")
      )
    }
    const method = req.method
    const reqBody = req.body
    const gzip = asksForGzip(req.headers)
    const open = httpOpenFrame(
      0,
      {
        method,
        path: req.path,
        query: stripQuestionMark(req.query),
        headers: gzip
          ? [...req.headers, ["accept-encoding", "gzip"]]
          : req.headers,
      },
      reqBody === null
    )
    if (open.payload.length > MAX_FRAME_PAYLOAD) {
      return Promise.reject(
        new TunnelError("too_large", "request head over one frame")
      )
    }
    const signal = req.signal
    if (signal?.aborted) return Promise.reject(fetchAbortedError())
    // Before the stream exists: a locked body must not leave one behind.
    let reader: ReadableStreamDefaultReader<Uint8Array> | null = null
    if (reqBody !== null) {
      try {
        reader = reqBody.getReader()
      } catch {
        return Promise.reject(
          new TunnelError("bad_request", "request body is locked")
        )
      }
    }
    const cancelReader = (reason: unknown) => {
      reader?.cancel(reason).catch(() => undefined)
    }

    // No deadline of its own for the response head: some Host calls run for
    // many minutes, the heartbeat notices a dead link (and the teardown fails
    // every stream), and only the caller knows how long it is willing to
    // wait. It gives up through `signal`, which resets the stream.
    return new Promise<TunnelResponse>((resolve, reject) => {
      let settled = false
      let body: BodyController | null = null
      // Assigned once the open leaves the queue (see `pending`).
      let st!: HttpStream
      let started = false
      const handlers: HttpHandlers = {
        head: (status, headers, fin) => {
          settled = true
          const nullBody =
            fin ||
            method.toUpperCase() === "HEAD" ||
            status === 204 ||
            status === 205 ||
            status === 304
          if (!nullBody) {
            body = createBody(
              (n) => this.credit(st, n),
              (discarded) => this.cancelResponse(st, discarded)
            )
          }
          let stream = body ? body.stream : null
          // Decoded here, so every caller gets the body the App asked for.
          if (gzip && isGzipEncoded(headers)) {
            headers = decodedHeaders(headers)
            stream =
              stream?.pipeThrough(new DecompressionStream("gzip")) ?? null
          }
          resolve({ status, headers, body: stream })
        },
        data: (payload, fin) => {
          if (body) body.push(payload, fin)
          else this.credit(st, payload.length)
        },
        fail: (err) => {
          cancelReader(err)
          if (!settled) {
            settled = true
            reject(err)
          } else {
            body?.fail(err)
          }
        },
        // The response (if one arrived) stays readable.
        stopRequest: () =>
          cancelReader(new TunnelError("reset", "stream ended")),
      }
      const pending: PendingOpen = {
        start: () => {
          started = true
          st = this.openHttp(open, handlers)
          if (reader === null) return
          this.pipeBody(st, reader).then(undefined, (err: unknown) => {
            cancelReader(err)
            if (st.released || this.state === "closed") return
            // The request body itself failed: abandon the exchange.
            this.resetStream(st)
            handlers.fail(
              err instanceof TunnelError
                ? err
                : new TunnelError("bad_request", "request body failed")
            )
          })
        },
        fail: (err) => handlers.fail(err),
      }
      signal?.addEventListener(
        "abort",
        () => {
          if (this.unqueueOpen(pending)) {
            handlers.fail(fetchAbortedError())
          } else if (started && !st.released) {
            this.resetStream(st)
            handlers.fail(fetchAbortedError())
          }
        },
        { once: true }
      )
      this.whenSlot(pending)
    })
  }

  openWebSocket(
    path: string,
    query: string,
    protocols: string[]
  ): TunnelSocket {
    let st: WsStream | null = null
    const socket = new Socket(
      (data) => {
        if (!st) throw notOpenError()
        this.wsSend(st, data)
      },
      (code, reason) => {
        if (st) this.wsClose(st, code, reason)
        // Closed while waiting for a slot: ends like a close before the
        // accept, with nothing sent.
        else if (this.unqueueOpen(pending)) fail(null)
      }
    )
    const fail = (status: number | null) => {
      queueMicrotask(() => {
        if (status === null) safeCall(() => socket.onclose?.(1006, "", false))
        else safeCall(() => socket.onreject?.(status))
      })
      return socket
    }
    if (this.state !== "ready") return fail(null)
    if (!WS_PATHS.includes(path)) return fail(404)
    const open = wsOpenFrame(0, {
      path,
      query: stripQuestionMark(query),
      protocols,
    })
    if (open.payload.length > MAX_FRAME_PAYLOAD) return fail(414)
    const pending: PendingOpen = {
      start: () => {
        const id = this.allocStreamId()
        if (id === null) {
          fail(null)
          return
        }
        const ws: WsStream = {
          ...this.streamBase(id),
          kind: "ws",
          socket,
          state: "opening",
          closeSent: false,
          closeReceived: false,
          partial: null,
          partialSize: 0,
          partialBinary: false,
          sendChain: Promise.resolve(),
          closeTimer: null,
          notified: false,
        }
        st = ws
        this.streams.set(id, ws)
        this.enqueue(ws, { ...open, stream: id })
      },
      fail: () => {
        fail(null)
      },
    }
    this.whenSlot(pending)
    return socket
  }

  upload(req: UploadRequest): Promise<UploadResult> {
    if (req.signal.aborted) {
      return Promise.reject(new UploadError("aborted", "upload cancelled"))
    }
    for (const { file } of req.files) {
      if (file.size > SHELL_UPLOAD_MAX_FILE) {
        return Promise.reject(
          new UploadError("too_large", `${file.name} is over the limit`)
        )
      }
    }
    if (this.state !== "ready") {
      return Promise.reject(new UploadError("tunnel", "tunnel not ready"))
    }
    const target = splitPath(req.path)
    if (!target.path.startsWith("/")) {
      return Promise.reject(new UploadError("tunnel", "bad upload path"))
    }
    const boundary = `----codeg-relay-${hexEncode(randomBytes(16))}`
    const { segments, total } = buildMultipart(req.fields, req.files, boundary)
    const open = httpOpenFrame(
      0,
      {
        method: "POST",
        path: target.path,
        query: target.query,
        headers: [
          ["content-type", `multipart/form-data; boundary=${boundary}`],
          ["content-length", String(total)],
        ],
      },
      false
    )
    if (open.payload.length > MAX_FRAME_PAYLOAD) {
      return Promise.reject(new UploadError("tunnel", "upload path too long"))
    }

    return new Promise<UploadResult>((resolve, reject) => {
      let settled = false
      let status = 0
      let headers: HeaderList = []
      const chunks: Uint8Array[] = []
      let size = 0
      const finish = (err: UploadError | null) => {
        if (settled) return
        let text = ""
        if (!err) {
          try {
            const decoder = new TextDecoder()
            for (const chunk of chunks) {
              text += decoder.decode(chunk, { stream: true })
            }
            text += decoder.decode()
          } catch (e) {
            err = new UploadError(
              "tunnel",
              e instanceof Error ? e.message : "reading the response failed"
            )
          }
        }
        settled = true
        req.signal.removeEventListener("abort", onAbort)
        if (err) reject(err)
        else resolve({ status, headers, body: text })
      }
      const handlers: HttpHandlers = {
        head: (s, h, fin) => {
          status = s
          headers = h
          if (fin) finish(null)
        },
        data: (payload, fin) => {
          this.credit(st, payload.length)
          size += payload.length
          if (size > MAX_UPLOAD_RESPONSE) {
            this.resetStream(st)
            finish(new UploadError("tunnel", "upload response too large"))
            return
          }
          if (payload.length > 0) chunks.push(payload)
          if (fin) finish(null)
        },
        fail: (err) => {
          finish(new UploadError("tunnel", err.message))
        },
        // writeMultipart() stops by itself once the stream is released.
        stopRequest: () => undefined,
      }
      const onAbort = () => {
        if (settled) return
        // Still queued: nothing was sent, there is no stream to reset.
        if (!this.unqueueOpen(pending)) this.resetStream(st)
        finish(new UploadError("aborted", "upload cancelled"))
      }
      // Assigned once the open leaves the queue (see `pending`).
      let st!: HttpStream
      const pending: PendingOpen = {
        start: () => {
          st = this.openHttp(open, handlers)
          this.writeMultipart(st, segments, total, req.onProgress).catch(
            (err: unknown) => {
              if (settled || st.released || this.state === "closed") return
              this.resetStream(st)
              finish(
                new UploadError(
                  "tunnel",
                  err instanceof Error ? err.message : "reading the file failed"
                )
              )
            }
          )
        },
        fail: (err) => handlers.fail(err),
      }
      req.signal.addEventListener("abort", onAbort)
      this.whenSlot(pending)
    })
  }

  // -------------------------------------------------------------------------
  // Streams.

  private streamBase(id: number): StreamBase {
    return {
      id,
      sendWindow: STREAM_WINDOW,
      out: [],
      scheduled: false,
      openSent: false,
      recvOutstanding: 0,
      noCredit: false,
      released: false,
    }
  }

  private allocStreamId(): number | null {
    const id = this.nextStreamId
    if (id > MAX_STREAM_ID) return null
    this.nextStreamId += 2
    return id
  }

  private openHttp(open: Frame, handlers: HttpHandlers): HttpStream {
    const id = this.allocStreamId()
    const st: HttpStream = {
      ...this.streamBase(id ?? 0),
      kind: "http",
      finQueued: (open.flags & Flags.FIN) !== 0,
      finSent: false,
      recvState: "head",
      handlers,
    }
    if (id === null) {
      st.released = true
      queueMicrotask(() =>
        handlers.fail(new TunnelError("closed", "stream ids exhausted"))
      )
      return st
    }
    this.streams.set(id, st)
    this.enqueue(st, { ...open, stream: id })
    return st
  }

  /**
   * Runs `p` now if a stream slot is free and no earlier open is waiting,
   * else queues it until a stream is released.
   */
  private whenSlot(p: PendingOpen): void {
    if (this.openQueue.length === 0 && this.streams.size < this.maxStreams) {
      p.start()
    } else {
      this.openQueue.push(p)
    }
  }

  /** Drops a waiting open; false if it already started (or failed). */
  private unqueueOpen(p: PendingOpen): boolean {
    const i = this.openQueue.indexOf(p)
    if (i < 0) return false
    this.openQueue.splice(i, 1)
    return true
  }

  private startQueuedOpens(): void {
    while (this.state === "ready" && this.streams.size < this.maxStreams) {
      const next = this.openQueue.shift()
      if (!next) return
      next.start()
    }
  }

  /** Streams a request body as DATA, then an empty DATA with FIN. */
  private async pipeBody(
    st: HttpStream,
    reader: ReadableStreamDefaultReader<Uint8Array>
  ): Promise<void> {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      const bytes = toBytes(value)
      if (bytes.length > 0) await this.writeData(st, bytes, false, false)
    }
    await this.writeData(st, EMPTY, false, true)
  }

  private async writeMultipart(
    st: HttpStream,
    segments: MultipartSegment[],
    total: number,
    onProgress: (sent: number, total: number) => void
  ): Promise<void> {
    let pending: Uint8Array[] = []
    let pendingLen = 0
    let sent = 0
    const flush = async () => {
      const chunk = concatBytes(...pending)
      pending = []
      pendingLen = 0
      await this.writeData(st, chunk, false, sent + chunk.length === total)
      sent += chunk.length
      const s = sent
      safeCall(() => onProgress(s, total))
    }
    for (const seg of segments) {
      const size = seg instanceof Uint8Array ? seg.length : seg.size
      let off = 0
      while (off < size) {
        const take = Math.min(SHELL_UPLOAD_SLICE - pendingLen, size - off)
        let part: Uint8Array
        if (seg instanceof Uint8Array) {
          part = seg.subarray(off, off + take)
        } else {
          part = new Uint8Array(await seg.slice(off, off + take).arrayBuffer())
          if (part.length !== take) {
            throw new Error("the file changed while uploading")
          }
        }
        if (st.released || this.state === "closed") return
        pending.push(part)
        pendingLen += take
        off += take
        if (pendingLen === SHELL_UPLOAD_SLICE) await flush()
      }
    }
    if (pendingLen > 0) await flush()
  }

  /**
   * Queues `bytes` as DATA frames of at most one upload slice, each after
   * its credit is available. `fin` goes on the last frame; `binary` on all.
   */
  private async writeData(
    st: Stream,
    bytes: Uint8Array,
    binary: boolean,
    fin: boolean
  ): Promise<void> {
    let off = 0
    do {
      const n = Math.min(SHELL_UPLOAD_SLICE, bytes.length - off)
      const last = off + n >= bytes.length
      await this.acquire(st, n)
      let flags: number = binary ? Flags.BINARY : 0
      if (last && fin) flags |= Flags.FIN
      this.enqueue(st, dataFrame(st.id, bytes.subarray(off, off + n), flags))
      if (last && fin && st.kind === "http") st.finQueued = true
      off += n
    } while (off < bytes.length)
  }

  /** Abandons a stream from our side. */
  private resetStream(st: Stream): void {
    if (st.released) return
    const announce = st.openSent && this.state !== "closed"
    this.release(st, true)
    if (announce) this.sendUrgent(resetFrame(st.id))
    if (st.kind === "http") st.handlers.stopRequest()
  }

  /** The consumer cancelled a response body, dropping `discarded` bytes. */
  private cancelResponse(st: HttpStream, discarded: number): void {
    if (st.released || (st.recvState === "done" && st.finQueued)) {
      // The response is complete and its accounting stays normal: credit
      // what was never read (a no-op after a reset or teardown).
      this.credit(st, discarded)
      return
    }
    // A reset settles the stream's receive accounting by itself.
    this.resetStream(st)
  }

  private release(st: Stream, reset: boolean): void {
    if (st.released) return
    st.released = true
    this.streams.delete(st.id)
    st.out.length = 0
    if (st.kind === "ws") {
      if (st.closeTimer !== null) clearTimeout(st.closeTimer)
      st.closeTimer = null
      this.dropPartial(st)
    }
    const err = new TunnelError("reset", "stream ended")
    this.creditWaiters = this.creditWaiters.filter((w) => {
      if (w.st !== st) return true
      clearTimeout(w.timer)
      w.reject(err)
      return false
    })
    const outstanding = STREAM_WINDOW - st.sendWindow
    if (reset) {
      this.connSendWindow = Math.min(
        CONN_WINDOW,
        this.connSendWindow + outstanding
      )
      this.connRecvOutstanding -= st.recvOutstanding
      st.recvOutstanding = 0
      st.noCredit = true
      this.remember(st.id, { outstanding: 0, reset: true })
      this.serviceWaiters()
    } else if (outstanding > 0) {
      this.remember(st.id, { outstanding, reset: false })
    }
    // Later, so that a RESET our caller is about to queue is sent before
    // the next open (the Host must have released this stream by then).
    if (this.openQueue.length > 0) {
      queueMicrotask(() => this.startQueuedOpens())
    }
  }

  private remember(id: number, info: Released): void {
    this.released.set(id, info)
    if (this.released.size > MAX_RELEASED) {
      const oldest = this.released.keys().next()
      if (!oldest.done) this.released.delete(oldest.value)
    }
  }

  private dropPartial(st: WsStream): void {
    this.reassembly -= st.partialSize
    st.partial = null
    st.partialSize = 0
  }

  // -------------------------------------------------------------------------
  // Flow control.

  private acquire(st: Stream, n: number): Promise<void> {
    if (this.state === "closed") return Promise.reject(this.closedError())
    if (st.released) {
      return Promise.reject(new TunnelError("reset", "stream ended"))
    }
    if (st.sendWindow >= n && this.connSendWindow >= n) {
      st.sendWindow -= n
      this.connSendWindow -= n
      return Promise.resolve()
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(
        () =>
          this.teardown(CloseCode.TIMEOUT, "flow-control window stalled", true),
        this.stallMs
      )
      this.creditWaiters.push({ st, n, resolve, reject, timer })
    })
  }

  private serviceWaiters(): void {
    this.creditWaiters = this.creditWaiters.filter((w) => {
      if (w.st.sendWindow < w.n || this.connSendWindow < w.n) return true
      w.st.sendWindow -= w.n
      this.connSendWindow -= w.n
      clearTimeout(w.timer)
      w.resolve()
      return false
    })
  }

  private applyCredit(st: Stream, n: number): void {
    if (st.sendWindow + n > STREAM_WINDOW) {
      throw new Violation("CREDIT beyond the stream window")
    }
    if (this.connSendWindow + n > CONN_WINDOW) {
      throw new Violation("CREDIT beyond the connection window")
    }
    st.sendWindow += n
    this.connSendWindow += n
    this.serviceWaiters()
  }

  /** Receiver side: `n` bytes of DATA were consumed. */
  private credit(st: Stream, n: number): void {
    if (n === 0 || st.noCredit || this.state === "closed") return
    st.recvOutstanding -= n
    this.connRecvOutstanding -= n
    this.sendUrgent(creditFrame(st.id, n))
  }

  private accountRecv(st: Stream, n: number): void {
    if (
      st.recvOutstanding + n > STREAM_WINDOW ||
      this.connRecvOutstanding + n > CONN_WINDOW
    ) {
      throw new Violation("DATA beyond the flow-control window")
    }
    st.recvOutstanding += n
    this.connRecvOutstanding += n
  }

  // -------------------------------------------------------------------------
  // Writer.

  private sendUrgent(frame: Frame): void {
    if (this.state === "closed") return
    this.urgent.push(frame)
    this.kick()
  }

  private enqueue(st: Stream, frame: Frame): void {
    if (st.released || this.state === "closed") return
    st.out.push(frame)
    if (!st.scheduled) {
      st.scheduled = true
      this.schedule.push(st)
    }
    this.kick()
  }

  private kick(): void {
    if (this.pumping || this.state === "closed") return
    this.pumping = true
    void this.pump()
  }

  /** CTRL/CREDIT/PING/PONG/REKEY/RESET first, then streams round-robin. */
  private nextFrame(): Frame | null {
    const urgent = this.urgent.shift()
    if (urgent) return urgent
    for (;;) {
      const st = this.schedule.shift()
      if (!st) return null
      const frame = st.out.shift()
      if (!frame) {
        st.scheduled = false
        continue
      }
      if (st.out.length > 0) this.schedule.push(st)
      else st.scheduled = false
      this.onDequeued(st, frame)
      return frame
    }
  }

  private onDequeued(st: Stream, frame: Frame): void {
    if (frame.op === Op.HTTP_OPEN || frame.op === Op.WS_OPEN) {
      st.openSent = true
    }
    if (st.kind === "http") {
      const fin = (frame.flags & Flags.FIN) !== 0
      if (fin && (frame.op === Op.HTTP_OPEN || frame.op === Op.DATA)) {
        st.finSent = true
        if (st.recvState === "done") this.release(st, false)
      }
    } else if (frame.op === Op.WS_CLOSE) {
      st.closeSent = true
      if (st.closeReceived) this.release(st, false)
      else this.armWsCloseTimer(st)
    }
  }

  private rekeyDue(): boolean {
    return (
      this.sentSinceRekey >= this.rekeyAfterBytes ||
      Date.now() - this.lastRekeyAt >= this.rekeyAfterMs
    )
  }

  private async pump(): Promise<void> {
    try {
      for (;;) {
        if (this.state === "closed") return
        const frame = this.nextFrame()
        if (!frame) return
        const ciphertext = this.transport.encrypt(encodeFrame(frame))
        // Queued right behind the REKEY frame's encryption, so nothing else
        // (not even a final `bye`) can slip in between under the old key.
        const rekeyed =
          frame.op === Op.REKEY ? this.transport.rekeyOutgoing() : null
        if (rekeyed) rekeyed.catch(() => undefined)
        const ct = await ciphertext
        this.link.send(ct)
        if (rekeyed) {
          await rekeyed
          this.sentSinceRekey = 0
          this.lastRekeyAt = Date.now()
          this.rekeyQueued = false
        } else {
          this.sentSinceRekey += ct.length
          if (!this.rekeyQueued && this.rekeyDue()) {
            this.rekeyQueued = true
            this.urgent.unshift(rekeyFrame())
          }
        }
      }
    } catch (e) {
      this.teardown(
        CloseCode.PROTOCOL,
        e instanceof Error ? e.message : "encryption failed",
        true
      )
    } finally {
      this.pumping = false
    }
  }

  // -------------------------------------------------------------------------
  // Reader.

  private onWire(bytes: Uint8Array): void {
    if (this.state === "closed") return
    this.lastRecvAt = Date.now()
    // Any frame answers a probe: the link is alive.
    this.cancelProbe()
    this.inbox.push(bytes)
    if (!this.reading) void this.readLoop()
  }

  /** The link closed. Messages it delivered before closing are still read
   *  first (decryption is asynchronous): a Host's last word, such as
   *  `auth.fail` right before it hangs up, must not be lost. */
  private onLinkClose(code: number, reason: string): void {
    if (this.reading || this.inbox.length > 0) {
      this.linkClose = { code, reason }
      return
    }
    this.teardown(code, reason, false)
  }

  private async readLoop(): Promise<void> {
    this.reading = true
    try {
      while (this.inbox.length > 0 && this.state !== "closed") {
        const ct = this.inbox.shift() as Uint8Array
        const frame = decodeFrame(await this.transport.decrypt(ct))
        // Must happen before the next message is decrypted (protocol §10.5).
        if (frame.op === Op.REKEY) await this.transport.rekeyIncoming()
        // A getter: the loop condition's narrowing of `state` does not
        // survive the awaits above.
        if (this.isClosed) return
        this.handleFrame(frame)
      }
    } catch (e) {
      const code = e instanceof Violation ? e.closeCode : CloseCode.PROTOCOL
      this.teardown(code, e instanceof Error ? e.message : "bad frame", true)
    } finally {
      this.reading = false
      const closed = this.linkClose
      if (closed && this.inbox.length === 0) {
        this.linkClose = null
        this.teardown(closed.code, closed.reason, false)
      }
    }
  }

  private handleFrame(f: Frame): void {
    switch (f.op) {
      case Op.PING:
        this.sendUrgent(pongFrame(f))
        return
      case Op.PONG:
      case Op.REKEY:
        return
      case Op.CTRL:
        this.handleCtrl(parseCtrl(f.payload))
        return
      case Op.HTTP_OPEN:
      case Op.WS_OPEN:
        throw new Violation("only the Device opens streams")
    }
    const st = this.streams.get(f.stream)
    if (!st) {
      this.handleStrayFrame(f)
      return
    }
    if (f.op === Op.CREDIT) {
      this.applyCredit(st, decodeCredit(f.payload))
      return
    }
    if (f.op === Op.RESET) {
      this.release(st, true)
      if (st.kind === "http") {
        st.handlers.fail(new TunnelError("reset", "the host reset the stream"))
      } else {
        st.state = "done"
        this.notifyWsClose(st, 1006, "", false)
      }
      return
    }
    if (st.kind === "http") this.handleHttpFrame(st, f)
    else this.handleWsFrame(st, f)
  }

  /** A frame for a stream that is no longer (or never was) open. */
  private handleStrayFrame(f: Frame): void {
    const past = f.stream % 2 === 1 && f.stream < this.nextStreamId
    if (!past) throw new Violation("frame on an unknown stream")
    const released = this.released.get(f.stream)
    switch (f.op) {
      case Op.CREDIT: {
        // Racing the release: restores the connection window up to what
        // the stream still had outstanding; ignored after a reset.
        if (released && !released.reset) {
          const n = Math.min(decodeCredit(f.payload), released.outstanding)
          released.outstanding -= n
          this.connSendWindow = Math.min(CONN_WINDOW, this.connSendWindow + n)
          if (released.outstanding === 0) this.released.delete(f.stream)
          this.serviceWaiters()
        }
        return
      }
      case Op.RESET:
        return
    }
    if (!released?.reset) throw new Violation("frame on a released stream")
    // In flight when the stream was reset: credit DATA (the Host ignores
    // it, but the bytes are accounted the same on both ends) and drop it.
    if (f.op === Op.DATA && f.payload.length > 0) {
      this.sendUrgent(creditFrame(f.stream, f.payload.length))
    }
  }

  private handleHttpFrame(st: HttpStream, f: Frame): void {
    const fin = (f.flags & Flags.FIN) !== 0
    switch (f.op) {
      case Op.RESP_OPEN: {
        if (st.recvState !== "head") throw new Violation("second RESP_OPEN")
        const resp = parseRespOpen(f.payload)
        st.recvState = fin ? "done" : "body"
        st.handlers.head(resp.status, resp.headers, fin)
        if (fin) this.afterResponse(st)
        return
      }
      case Op.DATA: {
        if (st.recvState !== "body") {
          throw new Violation("DATA outside a response body")
        }
        this.accountRecv(st, f.payload.length)
        if (fin) st.recvState = "done"
        st.handlers.data(f.payload, fin)
        if (fin) this.afterResponse(st)
        return
      }
      default:
        throw new Violation("WebSocket frame on an HTTP stream")
    }
  }

  /** The response is complete; the request side decides about release. */
  private afterResponse(st: HttpStream): void {
    if (st.released) return
    if (st.finSent) this.release(st, false)
    // A response that ends before its request: stop sending the rest.
    else if (!st.finQueued) this.resetStream(st)
  }

  private handleWsFrame(st: WsStream, f: Frame): void {
    switch (f.op) {
      case Op.WS_ACCEPT: {
        if (st.state !== "opening") throw new Violation("unexpected WS_ACCEPT")
        const { protocol } = parseWsAccept(f.payload)
        st.state = "open"
        st.socket.protocol = protocol
        safeCall(() => st.socket.onaccept?.(protocol))
        return
      }
      case Op.WS_REJECT: {
        if (st.state !== "opening") throw new Violation("unexpected WS_REJECT")
        const { status } = parseWsReject(f.payload)
        st.state = "done"
        st.notified = true
        this.release(st, false)
        safeCall(() => st.socket.onreject?.(status))
        return
      }
      case Op.DATA:
        this.handleWsData(st, f)
        return
      case Op.WS_CLOSE: {
        if (st.state === "opening" || st.closeReceived) {
          throw new Violation("unexpected WS_CLOSE")
        }
        const close = parseWsClose(f.payload)
        st.closeReceived = true
        this.dropPartial(st)
        if (st.state === "open") {
          // Closed by the Host: answer with the same code (after any
          // message already being sent).
          const frame = wsCloseFrame(st.id, {
            code: close.code,
            reason: truncateReason(close.reason),
          })
          st.sendChain = st.sendChain.then(() => this.enqueue(st, frame))
        }
        st.state = "done"
        if (st.closeTimer !== null) clearTimeout(st.closeTimer)
        st.closeTimer = null
        this.notifyWsClose(st, close.code, close.reason, true)
        if (st.closeSent) this.release(st, false)
        return
      }
      default:
        throw new Violation("HTTP frame on a WebSocket stream")
    }
  }

  private handleWsData(st: WsStream, f: Frame): void {
    if (st.state === "opening" || st.closeReceived) {
      throw new Violation("DATA on a WebSocket that is not open")
    }
    const n = f.payload.length
    const binary = (f.flags & Flags.BINARY) !== 0
    const fin = (f.flags & Flags.FIN) !== 0
    this.accountRecv(st, n)
    if (st.partial === null) {
      st.partial = []
      st.partialBinary = binary
    } else if (st.partialBinary !== binary) {
      throw new Violation("text and binary DATA in one message")
    }
    if (st.partialSize + n > MAX_WS_MESSAGE) {
      throw new Violation("WebSocket message too large", CloseCode.OVER_LIMIT)
    }
    if (this.reassembly + n > MAX_REASSEMBLY) {
      throw new Violation("too much WebSocket data", CloseCode.OVER_LIMIT)
    }
    if (n > 0) st.partial.push(f.payload)
    st.partialSize += n
    this.reassembly += n
    // Credited on arrival: a message larger than the window must not wait
    // for its own end.
    this.credit(st, n)
    if (!fin) return
    const parts = st.partial
    this.dropPartial(st)
    // Messages that arrive after our close() are not delivered (as in a
    // browser WebSocket in the CLOSING state).
    if (st.state !== "open") return
    const bytes = parts.length === 1 ? parts[0] : concatBytes(...parts)
    let data: string | ArrayBuffer
    if (binary) {
      data =
        bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength
          ? (bytes.buffer as ArrayBuffer)
          : (bytes.slice().buffer as ArrayBuffer)
    } else {
      data = utf8Decode(bytes)
    }
    safeCall(() => st.socket.onmessage?.(data))
  }

  private wsSend(st: WsStream, data: string | ArrayBuffer | Uint8Array): void {
    if (st.state === "opening") throw notOpenError()
    if (st.state !== "open") return
    let bytes: Uint8Array
    let binary: boolean
    if (typeof data === "string") {
      bytes = utf8Encode(data)
      binary = false
    } else if (data instanceof ArrayBuffer) {
      bytes = new Uint8Array(data.slice(0))
      binary = true
    } else {
      bytes = data.slice()
      binary = true
    }
    st.sendChain = st.sendChain
      .then(() =>
        st.closeReceived ? undefined : this.writeData(st, bytes, binary, true)
      )
      .catch(() => undefined)
  }

  private wsClose(st: WsStream, code: number, reason: string): void {
    if (st.state === "opening") {
      // Never accepted: there is no WebSocket to close yet, so abandon the
      // stream (a WS_CLOSE is only valid after WS_ACCEPT).
      st.state = "done"
      this.resetStream(st)
      queueMicrotask(() => this.notifyWsClose(st, 1006, "", false))
      return
    }
    if (st.state !== "open") return
    st.state = "closing"
    const frame = wsCloseFrame(st.id, {
      code: code & 0xffff,
      reason: truncateReason(reason),
    })
    // Messages queued before it are still sent (governed by the credit
    // stall timeout); the wait for the Host's reply starts once the close
    // is on the wire (see onDequeued).
    st.sendChain = st.sendChain.then(() => this.enqueue(st, frame))
  }

  /** Our WS_CLOSE was sent: give the Host a while to answer it. */
  private armWsCloseTimer(st: WsStream): void {
    if (st.closeTimer !== null) clearTimeout(st.closeTimer)
    st.closeTimer = setTimeout(() => {
      st.closeTimer = null
      if (st.released) return
      st.state = "done"
      this.resetStream(st)
      this.notifyWsClose(st, 1006, "", false)
    }, this.wsCloseTimeoutMs)
  }

  private notifyWsClose(
    st: WsStream,
    code: number,
    reason: string,
    clean: boolean
  ): void {
    if (st.notified) return
    st.notified = true
    safeCall(() => st.socket.onclose?.(code, reason, clean))
  }

  // -------------------------------------------------------------------------
  // CTRL.

  private handleCtrl(msg: CtrlMessage): void {
    if (this.state === "ready") {
      this.handleReadyCtrl(msg)
      return
    }
    if (this.ctrlWaiter) {
      const w = this.ctrlWaiter
      this.ctrlWaiter = null
      w.resolve(msg)
      return
    }
    if (this.pendingCtrl.length >= MAX_PENDING_CTRL) {
      throw new Violation("too many CTRL messages before ready")
    }
    this.pendingCtrl.push(msg)
  }

  private handleReadyCtrl(msg: CtrlMessage): void {
    switch (msg.t) {
      case "relays.update": {
        const relays = msg.relays.map((r) => ({ id: r.id, url: r.url }))
        updateHostRelays(this.hostId, relays).catch((e: unknown) =>
          console.error("[relay-shell] saving the relay list failed", e)
        )
        break
      }
      case "bye":
        break
      default:
        throw new Violation(`unexpected CTRL ${msg.t} after ready`)
    }
    const cb = this.oncontrol
    if (cb) safeCall(() => cb(msg))
  }

  // -------------------------------------------------------------------------
  // Liveness and teardown.

  private startPings(): void {
    if (this.pingTimer !== null) clearInterval(this.pingTimer)
    this.pingTimer = setInterval(
      () => this.sendUrgent(pingFrame()),
      this.visible ? this.visiblePingMs : this.hiddenPingMs
    )
  }

  private idleTimeoutMs(): number {
    return this.visible ? this.visibleIdleMs : this.hiddenIdleMs
  }

  private silentSince(): number {
    return Math.max(this.lastRecvAt, this.idleSince)
  }

  private armIdle(): void {
    if (this.idleTimer !== null) clearTimeout(this.idleTimer)
    const remaining = this.silentSince() + this.idleTimeoutMs() - Date.now()
    this.idleTimer = setTimeout(
      () => {
        this.idleTimer = null
        if (this.state === "closed") return
        if (Date.now() - this.silentSince() >= this.idleTimeoutMs()) {
          this.teardown(CloseCode.TIMEOUT, "the host stopped answering", true)
        } else {
          this.armIdle()
        }
      },
      Math.max(remaining, 0)
    )
  }

  private cancelProbe(): void {
    if (this.probeTimer !== null) clearTimeout(this.probeTimer)
    this.probeTimer = null
  }

  private sendPresence(): void {
    this.sendUrgent(ctrlFrame({ t: "presence", visible: this.visible }))
  }

  private closedError(): TunnelError {
    const info = this.closeInfo ?? { code: 1006, reason: "" }
    return new TunnelError(
      "closed",
      info.reason || `tunnel closed (${info.code})`,
      info.code
    )
  }

  private notReadyError(): TunnelError {
    return this.state === "closed"
      ? this.closedError()
      : new TunnelError("closed", "tunnel not ready")
  }

  /**
   * Ends everything once: open sockets get `onclose(1006)`, pending fetches
   * and bodies fail, `onclose` reports the tunnel's close code.
   */
  private teardown(
    code: number,
    reason: string,
    closeLink: boolean,
    bye?: string
  ): void {
    if (this.state === "closed") return
    const dropped = this.state === "ready" && !this.endedByCaller
    this.state = "closed"
    this.closeInfo = { code, reason }
    if (this.pingTimer !== null) clearInterval(this.pingTimer)
    if (this.idleTimer !== null) clearTimeout(this.idleTimer)
    this.pingTimer = null
    this.idleTimer = null
    this.cancelProbe()
    this.urgent.length = 0
    this.schedule.length = 0
    this.inbox.length = 0

    const err = this.closedError()
    for (const w of this.creditWaiters.splice(0)) {
      clearTimeout(w.timer)
      w.reject(err)
    }
    if (this.ctrlWaiter) {
      const w = this.ctrlWaiter
      this.ctrlWaiter = null
      w.reject(err)
    }
    const streams = Array.from(this.streams.values())
    this.streams.clear()
    for (const st of streams) {
      st.released = true
      st.out.length = 0
      if (st.kind === "http") {
        st.handlers.fail(err)
      } else {
        if (st.closeTimer !== null) clearTimeout(st.closeTimer)
        st.closeTimer = null
        st.state = "done"
        this.notifyWsClose(st, 1006, "", false)
      }
    }
    for (const p of this.openQueue.splice(0)) p.fail(err)

    if (closeLink) {
      const link = this.link
      if (bye !== undefined) {
        // Encrypted after anything the writer already has in flight, so
        // the Host can still read it.
        void this.transport
          .encrypt(encodeFrame(ctrlFrame({ t: "bye", reason: bye })))
          .then(
            (ct) => link.send(ct),
            () => undefined
          )
          .finally(() => link.close(code, reason))
      } else {
        link.close(code, reason)
      }
    }
    const onEnd = this.onEnd
    this.onEnd = null
    if (onEnd) safeCall(() => onEnd(dropped))
    const cb = this.onclose
    if (cb) safeCall(() => cb({ code, reason }))
  }
}
