/**
 * Pairing and resuming (protocol §9.3, §9.4): race the Host's relays, run
 * the Noise handshake on each accepted connection, keep the first one that
 * completes and wait for the Host's `ready`.
 */
import {
  b64uDecodeLen,
  b64uEncode,
  randomBytes,
  utf8Decode,
  utf8Encode,
} from "../proto/bytes.ts"
import { ProtoError } from "../proto/errors.ts"
import type { CtrlMessage, LinkRelay } from "../proto/frame.ts"
import type { X25519KeyPair } from "../proto/keys.ts"
import {
  NoiseInitiator,
  noisePrologue,
  type NoiseHandshakeResult,
} from "../proto/noise.ts"
import {
  isPairingLinkExpired,
  pairingGate,
  pairingLinkSecrets,
  pairingPsk,
  sasCode,
  tokenHash,
  type ParsedPairingLink,
} from "../proto/pairing.ts"
import {
  PAIR_APPROVAL_TIMEOUT_MS,
  PAIR_RELAY_STAGGER_MS,
  PROTOCOL_VERSION,
  pairHello,
  parseMsg2,
  resumeHello,
  serializeMsg1Pair,
  serializeMsg1Resume,
  type DeviceHello,
  type Msg2,
} from "../proto/wire.ts"
import {
  getDeviceKey,
  saveHost,
  updateHostName,
  type HostRecord,
} from "../store/devices.ts"
import { currentUserAgent } from "../store/meta.ts"
import {
  abortReason,
  ACCEPT_TIMEOUT_MS,
  ConnectError,
  connectRelay,
  type RelayConnection,
} from "./connect.ts"
import { Tunnel, TunnelError, type TunnelTimings } from "./tunnel.ts"

export { Tunnel, TunnelError, UploadError } from "./tunnel.ts"
export type {
  Ctrl,
  TunnelErrorCode,
  TunnelRequest,
  TunnelResponse,
  TunnelSocket,
  UploadErrorCode,
  UploadRequest,
  UploadResult,
} from "./tunnel.ts"
export type { HostRecord } from "../store/devices.ts"
export type { ParsedPairingLink } from "../proto/pairing.ts"

export type TunnelPhase =
  | "connecting"
  | "awaiting_approval"
  | "ready"
  | "closed"

export interface PairResult {
  record: HostRecord
  tunnel: Tunnel
}

export type PairingErrorCode =
  | "superseded"
  | "denied"
  | "timeout"
  | "expired"
  | "unreachable"
  | "host_offline"
  | "gate_rejected"
  | "protocol"

export class PairingError extends Error {
  readonly code: PairingErrorCode
  /** The relay/Host close code behind the error, when there was one. */
  readonly closeCode: number | null

  constructor(code: PairingErrorCode, message?: string, closeCode?: number) {
    super(message ? `${code}: ${message}` : code)
    this.name = "PairingError"
    this.code = code
    this.closeCode = closeCode ?? null
  }
}

export type ResumeErrorCode =
  | "unknown_device"
  | "unreachable"
  | "host_offline"
  | "protocol"

export class ResumeError extends Error {
  readonly code: ResumeErrorCode
  readonly closeCode: number | null
  /** The Host itself said `auth.fail` (not just one relay's gate). */
  readonly fromHost: boolean

  constructor(
    code: ResumeErrorCode,
    message?: string,
    closeCode?: number,
    fromHost = false
  ) {
    super(message ? `${code}: ${message}` : code)
    this.name = "ResumeError"
    this.code = code
    this.closeCode = closeCode ?? null
    this.fromHost = fromHost
  }
}

export interface PairOptions {
  deviceName: string
  onSas: (sas: string) => void
  signal?: AbortSignal
  onPhase?: (phase: TunnelPhase) => void
}

export interface ResumeOptions {
  signal?: AbortSignal
  onPhase?: (phase: TunnelPhase) => void
}

/** Timeouts of the handshake phase; tests shorten them. */
export const clientTimings: {
  staggerMs: number
  acceptTimeoutMs: number
  msg2TimeoutMs: number
  pendingTimeoutMs: number
  approvalTimeoutMs: number
  readyTimeoutMs: number
  tunnel: TunnelTimings
} = {
  staggerMs: PAIR_RELAY_STAGGER_MS,
  acceptTimeoutMs: ACCEPT_TIMEOUT_MS,
  msg2TimeoutMs: 20_000,
  pendingTimeoutMs: 20_000,
  // The Host gives its user 5 minutes; allow for clocks and delivery.
  approvalTimeoutMs: PAIR_APPROVAL_TIMEOUT_MS + 30_000,
  readyTimeoutMs: 20_000,
  tunnel: {},
}

// ---------------------------------------------------------------------------
// Racing the relays.

interface AttemptContext {
  /** Aborted when another attempt won or the caller gave up. */
  signal: AbortSignal
  /** The relay sent `accepted`: hold back further attempts meanwhile. */
  accepted(): void
}

type RaceResult<T> = { ok: true; value: T } | { ok: false; errors: unknown[] }

/**
 * Runs `attempt` on the relays in order: the first at once, each further
 * one `staggerMs` later, none while an accepted attempt is still in its
 * handshake (and the next one right away once nothing is running). The
 * first attempt to resolve wins; the others are aborted, and any that
 * still completes is handed to `discard`. Rejects only when `signal` aborts.
 */
function raceRelays<T>(
  relays: LinkRelay[],
  attempt: (relay: LinkRelay, ctx: AttemptContext) => Promise<T>,
  discard: (value: T) => void,
  signal?: AbortSignal
): Promise<RaceResult<T>> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(abortReason(signal))
      return
    }
    const attempts = new AbortController()
    const errors: unknown[] = []
    let next = 0
    let running = 0
    let acceptedRunning = 0
    let done = false
    let timer: ReturnType<typeof setTimeout> | null = null

    const clearTimer = () => {
      if (timer !== null) clearTimeout(timer)
      timer = null
    }
    const finish = (result: RaceResult<T> | null, err?: unknown) => {
      if (done) return
      done = true
      clearTimer()
      signal?.removeEventListener("abort", onAbort)
      attempts.abort()
      if (result) resolve(result)
      else reject(err)
    }
    const onAbort = () => finish(null, signal ? abortReason(signal) : null)

    const scheduleNext = () => {
      if (done || timer !== null || acceptedRunning > 0) return
      if (next >= relays.length) {
        if (running === 0) finish({ ok: false, errors })
        return
      }
      if (running === 0) {
        launch()
        return
      }
      timer = setTimeout(() => {
        timer = null
        if (!done && acceptedRunning === 0) launch()
      }, clientTimings.staggerMs)
    }

    const launch = () => {
      const relay = relays[next++]
      running++
      let accepted = false
      const ctx: AttemptContext = {
        signal: attempts.signal,
        accepted: () => {
          if (accepted || done) return
          accepted = true
          acceptedRunning++
          clearTimer()
        },
      }
      const settle = () => {
        running--
        if (accepted) acceptedRunning--
      }
      attempt(relay, ctx).then(
        (value) => {
          settle()
          if (done) discard(value)
          else finish({ ok: true, value })
        },
        (err: unknown) => {
          settle()
          if (done) return
          errors.push(err)
          scheduleNext()
        }
      )
      scheduleNext()
    }

    signal?.addEventListener("abort", onAbort)
    scheduleNext()
  })
}

// ---------------------------------------------------------------------------
// One relay: connect, handshake.

interface HandshakeParams {
  hostId: string
  hello: DeviceHello
  pattern: "IKpsk1" | "IK"
  psk: Uint8Array | null
  deviceKey: X25519KeyPair
  hostNoisePk: Uint8Array
  msg1: Uint8Array
}

interface Handshaken {
  conn: RelayConnection
  hs: NoiseHandshakeResult
  msg2: Msg2
}

/**
 * The per-relay part shared by pairing, resuming and reconnecting:
 * `accepted`, then Noise msg1/msg2 under the relay's `connId`.
 */
async function handshakeOnRelay(
  relay: LinkRelay,
  ctx: AttemptContext,
  p: HandshakeParams
): Promise<Handshaken> {
  const conn = await connectRelay(relay, p.hostId, p.hello, {
    signal: ctx.signal,
    timeoutMs: clientTimings.acceptTimeoutMs,
  })
  ctx.accepted()
  const onAbort = () => conn.close(1000, "")
  ctx.signal.addEventListener("abort", onAbort)
  try {
    if (ctx.signal.aborted) throw abortReason(ctx.signal)
    const initiator = await NoiseInitiator.create({
      pattern: p.pattern,
      prologue: noisePrologue(p.hostId, conn.connId),
      staticKey: p.deviceKey,
      remoteStatic: p.hostNoisePk,
      psk: p.psk,
    })
    conn.send(await initiator.writeMessage1(p.msg1))
    const reply = await conn.next(clientTimings.msg2TimeoutMs)
    // Decrypting msg2 proves the peer holds the expected Host key (and,
    // when pairing, the PSK from the link).
    const hs = await initiator.readMessage2(reply)
    const msg2 = parseMsg2(utf8Decode(hs.payload))
    return { conn, hs, msg2 }
  } catch (e) {
    conn.close(e instanceof ProtoError ? 4400 : 1000, "")
    throw e
  } finally {
    ctx.signal.removeEventListener("abort", onAbort)
  }
}

function newTunnel(hostId: string, h: Handshaken): Tunnel {
  return new Tunnel(h.conn, h.hs.transport, {
    ...clientTimings.tunnel,
    hostId,
    hostVersion: h.msg2.hostVersion,
    buildId: h.msg2.buildId,
    hostName: h.msg2.hostName,
  })
}

function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

function isAbort(e: unknown, signal?: AbortSignal): boolean {
  return signal?.aborted === true && e === signal.reason
}

// ---------------------------------------------------------------------------
// Pairing.

const PAIR_ERROR_ORDER: PairingErrorCode[] = [
  "superseded",
  "gate_rejected",
  "host_offline",
  "protocol",
  "unreachable",
]

function toPairingError(e: unknown): PairingError {
  if (e instanceof PairingError) return e
  if (e instanceof ConnectError) {
    const closeCode = e.closeCode ?? undefined
    switch (e.code) {
      case "superseded":
        return new PairingError("superseded", e.message, closeCode)
      case "credential":
        return new PairingError("gate_rejected", e.message, closeCode)
      case "host_offline":
        return new PairingError("host_offline", e.message, closeCode)
      case "protocol":
        return new PairingError("protocol", e.message, closeCode)
      default:
        return new PairingError("unreachable", e.message, closeCode)
    }
  }
  if (e instanceof ProtoError) return new PairingError("protocol", e.message)
  if (e instanceof TunnelError) {
    if (e.code === "closed" && e.closeCode === 4400) {
      return new PairingError("protocol", e.message, e.closeCode)
    }
    return new PairingError("unreachable", e.message, e.closeCode ?? undefined)
  }
  return new PairingError("unreachable", errorMessage(e))
}

function pickPairingError(errors: unknown[]): PairingError {
  const mapped = errors.map(toPairingError)
  for (const code of PAIR_ERROR_ORDER) {
    const hit = mapped.find((m) => m.code === code)
    if (hit) return hit
  }
  return mapped[0] ?? new PairingError("unreachable", "no relay")
}

/**
 * Pairs with the Host of `link`: returns the stored record and a ready
 * tunnel once the Host user allowed this device. `onSas` receives the
 * six-digit code to show while the Host decides. Aborting rejects with the
 * signal's reason.
 */
export async function pair(
  link: ParsedPairingLink,
  opts: PairOptions
): Promise<PairResult> {
  const { payload } = link
  const { signal } = opts
  if (signal?.aborted) throw abortReason(signal)
  if (isPairingLinkExpired(payload, Math.floor(Date.now() / 1000))) {
    throw new PairingError("expired", "the pairing link has expired")
  }
  let deviceKey: X25519KeyPair
  try {
    deviceKey = await getDeviceKey()
  } catch (e) {
    throw new PairingError("protocol", `device key: ${errorMessage(e)}`)
  }
  const { secret, hostNoisePk } = pairingLinkSecrets(payload)
  const [gate, psk] = await Promise.all([
    pairingGate(secret),
    pairingPsk(secret),
  ])
  // One token per pairing; the Host stores only its hash.
  const token = randomBytes(32)
  const msg1 = utf8Encode(
    serializeMsg1Pair({
      proto: [PROTOCOL_VERSION],
      name: opts.deviceName,
      ua: currentUserAgent(),
      tokenHash: await tokenHash(token),
    })
  )
  const params: HandshakeParams = {
    hostId: payload.hostId,
    hello: pairHello(gate),
    pattern: "IKpsk1",
    psk,
    deviceKey,
    hostNoisePk,
    msg1,
  }

  opts.onPhase?.("connecting")
  const race = await raceRelays(
    payload.relays,
    (relay, ctx) => handshakeOnRelay(relay, ctx, params),
    (late) => late.conn.close(1000, ""),
    signal
  )
  if (!race.ok) {
    opts.onPhase?.("closed")
    throw pickPairingError(race.errors)
  }
  const won = race.value
  const tunnel = newTunnel(payload.hostId, won)
  const onAbort = () => tunnel.close()
  signal?.addEventListener("abort", onAbort)
  try {
    if (signal?.aborted) throw abortReason(signal)
    const sas = await sasCode(won.hs.handshakeHash)
    const first = await tunnel.nextControl(clientTimings.pendingTimeoutMs)
    rejectIfDenied(first)
    if (first.t !== "pair.pending") throw unexpected(first)
    opts.onPhase?.("awaiting_approval")
    const onSas = opts.onSas
    try {
      onSas(sas)
    } catch (e) {
      console.error("[relay-shell] onSas failed", e)
    }

    let decision: CtrlMessage
    try {
      decision = await tunnel.nextControl(clientTimings.approvalTimeoutMs)
    } catch (e) {
      if (e instanceof TunnelError && e.code === "timeout") {
        throw new PairingError("timeout", "the host did not decide in time")
      }
      throw e
    }
    rejectIfDenied(decision)
    if (decision.t !== "pair.ok") throw unexpected(decision)

    // The Host has stored this device: keep the record even if `ready`
    // never arrives, so that a resume can pick it up.
    const record: HostRecord = {
      hostId: payload.hostId,
      hostNoisePk: payload.hostNoisePk,
      hostName: won.msg2.hostName || payload.name,
      tag: decision.tag,
      token: b64uEncode(token),
      relays: decision.relays.length > 0 ? decision.relays : payload.relays,
      pairedAt: Date.now(),
    }
    await saveHost(record)

    const ready = await tunnel.nextControl(clientTimings.readyTimeoutMs)
    if (ready.t !== "ready") throw unexpected(ready)
    tunnel.markReady(ready)
    if (ready.hostName !== "" && ready.hostName !== record.hostName) {
      record.hostName = ready.hostName
      await updateHostName(record.hostId, record.tag, ready.hostName)
    }
    opts.onPhase?.("ready")
    return { record, tunnel }
  } catch (e) {
    const protocol = e instanceof PairingError && e.code === "protocol"
    tunnel.abort(protocol ? 4400 : 1000, "")
    opts.onPhase?.("closed")
    if (signal?.aborted) throw abortReason(signal)
    throw toPairingError(e)
  } finally {
    signal?.removeEventListener("abort", onAbort)
  }
}

function rejectIfDenied(msg: CtrlMessage): void {
  if (msg.t === "pair.denied") {
    throw new PairingError(
      msg.reason === "timeout" ? "timeout" : "denied",
      `the host answered ${msg.reason}`
    )
  }
}

function unexpected(msg: CtrlMessage): PairingError {
  return new PairingError("protocol", `unexpected ${msg.t}`)
}

// ---------------------------------------------------------------------------
// Resume.

function toResumeError(e: unknown): ResumeError {
  if (e instanceof ResumeError) return e
  if (e instanceof ConnectError) {
    const closeCode = e.closeCode ?? undefined
    switch (e.code) {
      // The relay's device gate: 4403 per the protocol; 4401 treated alike.
      case "unknown_device":
      case "credential":
        return new ResumeError("unknown_device", e.message, closeCode)
      case "host_offline":
        return new ResumeError("host_offline", e.message, closeCode)
      case "protocol":
        return new ResumeError("protocol", e.message, closeCode)
      default:
        return new ResumeError("unreachable", e.message, closeCode)
    }
  }
  if (e instanceof ProtoError) return new ResumeError("protocol", e.message)
  if (e instanceof TunnelError) {
    if (e.code === "closed" && e.closeCode === 4403) {
      return new ResumeError("unknown_device", e.message, 4403)
    }
    if (e.code === "closed" && e.closeCode === 4400) {
      return new ResumeError("protocol", e.message, 4400)
    }
    return new ResumeError("unreachable", e.message, e.closeCode ?? undefined)
  }
  return new ResumeError("unreachable", errorMessage(e))
}

/**
 * A relay can refuse a device it does not list although the Host knows it
 * (each relay only gets the devices within its own quota), so only the
 * Host's own `auth.fail`, or every relay refusing, means "pair again".
 */
function pickResumeError(errors: unknown[]): ResumeError {
  const mapped = errors.map(toResumeError)
  const fromHost = mapped.find((m) => m.fromHost)
  if (fromHost) return fromHost
  if (mapped.length > 0 && mapped.every((m) => m.code === "unknown_device")) {
    return mapped[0]
  }
  for (const code of ["host_offline", "unreachable", "protocol"] as const) {
    const hit = mapped.find((m) => m.code === code)
    if (hit) return hit
  }
  return mapped[0] ?? new ResumeError("unreachable", "no relay")
}

/**
 * Reconnects to a paired Host: the first relay whose tunnel reaches `ready`
 * wins. Also the reconnect path after a lost tunnel. Aborting rejects with
 * the signal's reason.
 */
export async function resume(
  record: HostRecord,
  opts: ResumeOptions = {}
): Promise<Tunnel> {
  const { signal } = opts
  if (signal?.aborted) throw abortReason(signal)
  let hostNoisePk: Uint8Array
  let token: Uint8Array
  try {
    hostNoisePk = b64uDecodeLen(record.hostNoisePk, 32)
    token = b64uDecodeLen(record.token, 32)
  } catch (e) {
    throw new ResumeError("protocol", `stored pairing: ${errorMessage(e)}`)
  }
  if (record.relays.length === 0) {
    throw new ResumeError("unreachable", "no relay stored")
  }
  let deviceKey: X25519KeyPair
  try {
    deviceKey = await getDeviceKey()
  } catch (e) {
    throw new ResumeError("protocol", `device key: ${errorMessage(e)}`)
  }
  const params: HandshakeParams = {
    hostId: record.hostId,
    hello: resumeHello(record.tag, token),
    pattern: "IK",
    psk: null,
    deviceKey,
    hostNoisePk,
    msg1: utf8Encode(
      serializeMsg1Resume({ proto: [PROTOCOL_VERSION], tag: record.tag })
    ),
  }

  opts.onPhase?.("connecting")
  const race = await raceRelays(
    record.relays,
    (relay, ctx) => resumeOnRelay(relay, ctx, params),
    (late) => late.abort(1000, ""),
    signal
  )
  if (!race.ok) {
    opts.onPhase?.("closed")
    throw pickResumeError(race.errors)
  }
  const tunnel = race.value
  if (tunnel.hostName !== "" && tunnel.hostName !== record.hostName) {
    // Best effort: a renamed Host shows its new name next time.
    updateHostName(record.hostId, record.tag, tunnel.hostName).catch(
      (e: unknown) => console.error("[relay-shell] saving the host failed", e)
    )
  }
  opts.onPhase?.("ready")
  return tunnel
}

async function resumeOnRelay(
  relay: LinkRelay,
  ctx: AttemptContext,
  p: HandshakeParams
): Promise<Tunnel> {
  const h = await handshakeOnRelay(relay, ctx, p)
  const tunnel = newTunnel(p.hostId, h)
  const onAbort = () => tunnel.abort(1000, "")
  ctx.signal.addEventListener("abort", onAbort)
  try {
    if (ctx.signal.aborted) throw abortReason(ctx.signal)
    // The first transport message decides (protocol §9.4).
    const first = await tunnel.nextControl(clientTimings.readyTimeoutMs)
    if (first.t === "auth.fail") {
      throw new ResumeError(
        "unknown_device",
        `the host answered ${first.reason}`,
        undefined,
        true
      )
    }
    if (first.t !== "ready") {
      throw new ResumeError("protocol", `unexpected ${first.t}`)
    }
    tunnel.markReady(first)
    return tunnel
  } catch (e) {
    const protocol = e instanceof ResumeError && e.code === "protocol"
    tunnel.abort(protocol ? 4400 : 1000, "")
    throw isAbort(e, ctx.signal) ? e : toResumeError(e)
  } finally {
    ctx.signal.removeEventListener("abort", onAbort)
  }
}
