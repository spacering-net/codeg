/**
 * Test doubles for the tunnel tests: an in-memory link pair, a fake browser
 * WebSocket with a scriptable relay end, and `HostPeer`, a minimal Host that
 * speaks the protocol with the real Noise and frame code. Not part of the
 * Shell bundle (nothing outside tests imports it).
 */
import {
  b64uEncode,
  concatBytes,
  hexDecode,
  utf8Decode,
  utf8Encode,
} from "../proto/bytes.ts"
import {
  ctrlFrame,
  decodeFrame,
  encodeFrame,
  Op,
  parseCtrl,
  type CtrlMessage,
  type Frame,
} from "../proto/frame.ts"
import {
  ed25519FromSeed,
  ed25519Sign,
  generateX25519,
  type Ed25519KeyPair,
  type X25519KeyPair,
} from "../proto/keys.ts"
import {
  NoiseInitiator,
  noisePrologue,
  NoiseResponder,
  type NoisePattern,
  type NoiseTransport,
} from "../proto/noise.ts"
import type { WebSocketLike } from "./connect.ts"
import { Tunnel, type TunnelLink, type TunnelTimings } from "./tunnel.ts"

export interface CloseState {
  code: number
  reason: string
}

/** The test Host's Ed25519 identity seed (RFC 8032 test 1)... */
export const TEST_HOST_SEED =
  "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
/** ...and the hostId it derives (see the shared `hostId` vectors). */
export const TEST_HOST_ID = "eh7ddx5bksrgcytl7bkai36se4"
export const TEST_CONN_ID = "uLw_sXQLXL_ccFW4K3VcVQ"

export function testHostIdentity(): Promise<Ed25519KeyPair> {
  return ed25519FromSeed(hexDecode(TEST_HOST_SEED))
}

export function sleep(ms = 0): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/** Polls `check` until it holds (or fails the test after `timeoutMs`). */
export async function waitFor(
  check: () => boolean,
  timeoutMs = 2000
): Promise<void> {
  const until = Date.now() + timeoutMs
  while (!check()) {
    if (Date.now() > until) throw new Error("waitFor: condition not met")
    await sleep(5)
  }
}

export interface Deferred<T> {
  promise: Promise<T>
  resolve: (value: T) => void
  reject: (err: unknown) => void
}

export function deferred<T>(): Deferred<T> {
  let resolve: (value: T) => void = () => undefined
  let reject: (err: unknown) => void = () => undefined
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

/** Deterministic test bytes. */
export function patternBytes(len: number, seed = 1): Uint8Array {
  const out = new Uint8Array(len)
  for (let i = 0; i < len; i++) out[i] = (i * 31 + seed * 7) & 0xff
  return out
}

// ---------------------------------------------------------------------------
// In-memory link pair (stands in for a spliced relay connection).

export class MemoryLink implements TunnelLink {
  peer: MemoryLink | null = null
  closeState: { code: number; reason: string } | null = null
  private onMessage: ((bytes: Uint8Array) => void) | null = null
  private onClose: ((code: number, reason: string) => void) | null = null
  private readonly inbox: Uint8Array[] = []

  send(bytes: Uint8Array): void {
    if (this.closeState) return
    const peer = this.peer
    const copy = bytes.slice()
    setTimeout(() => peer?.deliver(copy), 0)
  }

  close(code: number, reason: string): void {
    if (this.closeState) return
    this.closeState = { code, reason }
    const peer = this.peer
    setTimeout(() => peer?.closedByPeer(code, reason), 0)
    this.fireClose(code, reason)
  }

  attach(
    onMessage: (bytes: Uint8Array) => void,
    onClose: (code: number, reason: string) => void
  ): void {
    this.onMessage = onMessage
    this.onClose = onClose
    for (const bytes of this.inbox.splice(0)) onMessage(bytes)
    const state = this.closeState
    if (state) queueMicrotask(() => this.fireClose(state.code, state.reason))
  }

  private deliver(bytes: Uint8Array): void {
    if (this.closeState) return
    if (this.onMessage) this.onMessage(bytes)
    else this.inbox.push(bytes)
  }

  private closedByPeer(code: number, reason: string): void {
    if (this.closeState) return
    this.closeState = { code, reason }
    this.fireClose(code, reason)
  }

  private fireClose(code: number, reason: string): void {
    const cb = this.onClose
    this.onClose = null
    if (cb) cb(code, reason)
  }
}

export function memoryLinkPair(): [MemoryLink, MemoryLink] {
  const a = new MemoryLink()
  const b = new MemoryLink()
  a.peer = b
  b.peer = a
  return [a, b]
}

// ---------------------------------------------------------------------------
// Fake browser WebSocket; `server` is the relay's end of it.

export class FakeWebSocket implements WebSocketLike {
  binaryType: BinaryType = "blob"
  readyState = 0
  onopen: ((ev: Event) => unknown) | null = null
  onmessage: ((ev: MessageEvent) => unknown) | null = null
  onclose: ((ev: CloseEvent) => unknown) | null = null
  onerror: ((ev: Event) => unknown) | null = null
  readonly url: string
  readonly server: FakeRelayEnd
  /** The close code/reason the Device used, if it closed. */
  deviceClose: { code: number; reason: string } | null = null

  constructor(url: string) {
    this.url = url
    this.server = new FakeRelayEnd(this)
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (this.readyState !== 1) throw new Error("FakeWebSocket is not open")
    let copy: string | Uint8Array
    if (typeof data === "string") copy = data
    else if (data instanceof ArrayBuffer) copy = new Uint8Array(data.slice(0))
    else copy = data.slice()
    setTimeout(() => this.server.receive(copy), 0)
  }

  close(code = 1000, reason = ""): void {
    if (this.readyState >= 2) return
    this.readyState = 2
    this.deviceClose = { code, reason }
    setTimeout(() => {
      this.server.peerClosed(code, reason)
      this.finishClose(code, reason)
    }, 0)
  }

  /** Internal: the close handshake finished. */
  finishClose(code: number, reason: string): void {
    if (this.readyState === 3) return
    this.readyState = 3
    const cb = this.onclose
    if (cb) cb({ code, reason, wasClean: code !== 1006 } as CloseEvent)
  }

  /** Host part of the URL, e.g. `relay-a.example`. */
  get relayHost(): string {
    return new URL(this.url).host
  }
}

/**
 * The relay's end of a `FakeWebSocket`: text frames go to `onText`, binary
 * frames to whoever `attach`es (a `HostPeer`), buffered until then.
 */
export class FakeRelayEnd implements TunnelLink {
  onText: ((text: string) => void) | null = null
  closed: { code: number; reason: string } | null = null
  private readonly ws: FakeWebSocket
  private onMessage: ((bytes: Uint8Array) => void) | null = null
  private onClose: ((code: number, reason: string) => void) | null = null
  private readonly inbox: Uint8Array[] = []

  constructor(ws: FakeWebSocket) {
    this.ws = ws
  }

  /** Completes the upgrade (`onopen` on the Device side). */
  open(): void {
    setTimeout(() => {
      if (this.ws.readyState !== 0) return
      this.ws.readyState = 1
      const cb = this.ws.onopen
      if (cb) cb(new Event("open"))
    }, 0)
  }

  sendText(text: string): void {
    this.deliver(text)
  }

  send(bytes: Uint8Array): void {
    const ab = bytes.slice().buffer as ArrayBuffer
    this.deliver(ab)
  }

  close(code: number, reason: string): void {
    if (this.closed) return
    this.closed = { code, reason }
    setTimeout(() => this.ws.finishClose(code, reason), 0)
    this.fireClose(code, reason)
  }

  attach(
    onMessage: (bytes: Uint8Array) => void,
    onClose: (code: number, reason: string) => void
  ): void {
    this.onMessage = onMessage
    this.onClose = onClose
    for (const bytes of this.inbox.splice(0)) onMessage(bytes)
    const state = this.closed
    if (state) queueMicrotask(() => this.fireClose(state.code, state.reason))
  }

  /** Internal: a frame from the Device. */
  receive(data: string | Uint8Array): void {
    if (this.closed) return
    if (typeof data === "string") {
      const cb = this.onText
      if (cb) cb(data)
    } else if (this.onMessage) {
      this.onMessage(data)
    } else {
      this.inbox.push(data)
    }
  }

  /** Internal: the Device closed. */
  peerClosed(code: number, reason: string): void {
    if (this.closed) return
    this.closed = { code, reason }
    this.fireClose(code, reason)
  }

  private deliver(data: string | ArrayBuffer): void {
    // Like a real socket, messages sent before `close` still arrive before
    // the close event (`finishClose` is queued after them); only the Device
    // side having closed drops them.
    if (this.closed) return
    setTimeout(() => {
      if (this.ws.readyState !== 1) return
      const cb = this.ws.onmessage
      if (cb) cb({ data } as MessageEvent)
    }, 0)
  }

  private fireClose(code: number, reason: string): void {
    const cb = this.onClose
    this.onClose = null
    if (cb) cb(code, reason)
  }
}

// ---------------------------------------------------------------------------
// A minimal Host.

const TRANSPORT_OPS: ReadonlySet<number> = new Set([
  Op.PING,
  Op.PONG,
  Op.CREDIT,
  Op.REKEY,
])

export class HostPeer {
  transport: NoiseTransport | null = null
  closed: { code: number; reason: string } | null = null
  private readonly link: TunnelLink
  private readonly inbox: Uint8Array[] = []
  private waiter: ((bytes: Uint8Array | null) => void) | null = null

  constructor(link: TunnelLink) {
    this.link = link
    link.attach(
      (bytes) => {
        const w = this.waiter
        if (w) {
          this.waiter = null
          w(bytes)
        } else {
          this.inbox.push(bytes)
        }
      },
      (code, reason) => {
        this.closed = { code, reason }
        const w = this.waiter
        this.waiter = null
        if (w) w(null)
      }
    )
  }

  /** The next raw message, or null on close/timeout. */
  rawNext(timeoutMs = 2000): Promise<Uint8Array | null> {
    const queued = this.inbox.shift()
    if (queued) return Promise.resolve(queued)
    if (this.closed) return Promise.resolve(null)
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.waiter = null
        resolve(null)
      }, timeoutMs)
      this.waiter = (bytes) => {
        clearTimeout(timer)
        resolve(bytes)
      }
    })
  }

  /** The next frame, or null when nothing arrives within `timeoutMs`. */
  async tryNext(timeoutMs = 100): Promise<Frame | null> {
    const ct = await this.rawNext(timeoutMs)
    if (!ct) return null
    const t = this.requireTransport()
    const frame = decodeFrame(await t.decrypt(ct))
    if (frame.op === Op.REKEY) await t.rekeyIncoming()
    return frame
  }

  async next(timeoutMs = 2000): Promise<Frame> {
    const frame = await this.tryNext(timeoutMs)
    if (!frame) {
      throw new Error(`no frame (closed: ${JSON.stringify(this.closed)})`)
    }
    return frame
  }

  /** The next frame that is not PING/PONG/CREDIT/REKEY. */
  async nextStreamFrame(timeoutMs = 2000): Promise<Frame> {
    for (;;) {
      const frame = await this.next(timeoutMs)
      if (!TRANSPORT_OPS.has(frame.op)) return frame
    }
  }

  async send(frame: Frame): Promise<void> {
    const t = this.requireTransport()
    const ct = await t.encrypt(encodeFrame(frame))
    this.link.send(ct)
    if (frame.op === Op.REKEY) await t.rekeyOutgoing()
  }

  sendRaw(bytes: Uint8Array): void {
    this.link.send(bytes)
  }

  close(code: number, reason: string): void {
    this.link.close(code, reason)
  }

  async waitClosed(timeoutMs = 2000): Promise<CloseState> {
    await waitFor(() => this.closed !== null, timeoutMs)
    return this.closed as CloseState
  }

  private requireTransport(): NoiseTransport {
    if (!this.transport) throw new Error("HostPeer: no Noise session yet")
    return this.transport
  }
}

export interface HostHandshake {
  msg1: Record<string, unknown>
  remoteStatic: Uint8Array
  handshakeHash: Uint8Array
}

export const TEST_MSG2 = {
  proto: 1,
  hostVersion: "0.56.0",
  buildId: "build-1",
  hostName: "Studio",
  caps: [],
}

/**
 * msg2 as a Host sends it: its identity key and that key's signature over
 * `"codeg-relay/noise\n" || hostNoisePk` (built here independently of the
 * library, so that the format itself is checked).
 */
export async function testMsg2(
  hostNoisePk: Uint8Array,
  identity?: Ed25519KeyPair
): Promise<Record<string, unknown>> {
  const id = identity ?? (await testHostIdentity())
  const message = concatBytes(utf8Encode("codeg-relay/noise\n"), hostNoisePk)
  return {
    ...TEST_MSG2,
    hostPk: b64uEncode(id.publicKey),
    noiseSig: b64uEncode(await ed25519Sign(id.privateKey, message)),
  }
}

/** Runs the responder side of the handshake on `peer`. */
export async function hostHandshake(
  peer: HostPeer,
  opts: {
    pattern: NoisePattern
    connId: string
    staticKey: X25519KeyPair
    psk?: Uint8Array | null
    msg2?: Record<string, unknown>
  }
): Promise<HostHandshake> {
  const responder = await NoiseResponder.create({
    pattern: opts.pattern,
    prologue: noisePrologue(TEST_HOST_ID, opts.connId),
    staticKey: opts.staticKey,
    psk: opts.psk ?? null,
  })
  const m1 = await peer.rawNext()
  if (!m1) throw new Error("no msg1")
  const r1 = await responder.readMessage1(m1)
  const msg2 = opts.msg2 ?? (await testMsg2(opts.staticKey.publicKey))
  const r2 = await responder.writeMessage2(utf8Encode(JSON.stringify(msg2)))
  peer.sendRaw(r2.message)
  peer.transport = r2.transport
  return {
    msg1: JSON.parse(utf8Decode(r1.payload)) as Record<string, unknown>,
    remoteStatic: r1.remoteStatic,
    handshakeHash: r2.handshakeHash,
  }
}

/**
 * A ready tunnel over a memory link, handshaken directly (no relay), with
 * the Host end returned for scripting. Heartbeats are off unless `timings`
 * turns them on. The `presence` the tunnel sends on `ready` is read (and
 * checked) here, so the Host end starts with nothing queued.
 */
export async function openTestTunnel(
  timings: TunnelTimings & { visible?: boolean } = {}
): Promise<{ tunnel: Tunnel; host: HostPeer; device: MemoryLink }> {
  const deviceStatic = await generateX25519()
  const hostStatic = await generateX25519()
  const prologue = noisePrologue(TEST_HOST_ID, TEST_CONN_ID)
  const initiator = await NoiseInitiator.create({
    pattern: "IK",
    prologue,
    staticKey: deviceStatic,
    remoteStatic: hostStatic.publicKey,
  })
  const responder = await NoiseResponder.create({
    pattern: "IK",
    prologue,
    staticKey: hostStatic,
  })
  await responder.readMessage1(await initiator.writeMessage1(utf8Encode("{}")))
  const r2 = await responder.writeMessage2(utf8Encode("{}"))
  const r = await initiator.readMessage2(r2.message)
  const [device, hostLink] = memoryLinkPair()
  const host = new HostPeer(hostLink)
  host.transport = r2.transport
  const tunnel = new Tunnel(device, r.transport, {
    pingIntervalMs: 3_600_000,
    visiblePingIntervalMs: 3_600_000,
    ...timings,
    hostId: TEST_HOST_ID,
    hostVersion: "0.0.0",
    buildId: "pending",
    hostName: "",
  })
  await host.send(
    ctrlFrame({
      t: "ready",
      hostVersion: "0.56.0",
      buildId: "build-1",
      hostName: "Studio",
    })
  )
  const ready = await tunnel.nextControl(2000)
  if (ready.t !== "ready") throw new Error(`expected ready, got ${ready.t}`)
  tunnel.markReady(ready)
  const presence = await nextCtrl(host)
  const visible = timings.visible ?? true
  if (presence.t !== "presence" || presence.visible !== visible) {
    throw new Error(`expected presence, got ${JSON.stringify(presence)}`)
  }
  return { tunnel, host, device }
}

/** The next frame that is a CTRL message, parsed (skips heartbeats). */
export async function nextCtrl(
  host: HostPeer,
  timeoutMs = 2000
): Promise<CtrlMessage> {
  for (;;) {
    const frame = await host.next(timeoutMs)
    if (frame.op === Op.CTRL) return parseCtrl(frame.payload)
  }
}
