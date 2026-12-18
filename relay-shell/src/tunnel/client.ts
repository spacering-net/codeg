/**
 * Pairing and resuming (protocol §9.3, §9.4): race the Host's relays, run
 * the Noise handshake on each accepted connection, keep the first one that
 * completes and wait for the Host's `ready`.
 *
 * Also the liveness of the tunnels built here (page visibility, probes) and
 * the last resort of finding the Host through the relay directory.
 */
import {
  b64uDecodeLen,
  b64uEncode,
  randomBytes,
  utf8Decode,
  utf8Encode,
} from "../proto/bytes.ts"
import { hostIdFromPk, isHostId, normalizeOrigin } from "../proto/codec.ts"
import { ProtoError } from "../proto/errors.ts"
import type { CtrlMessage, LinkRelay } from "../proto/frame.ts"
import { verifyNoiseBinding } from "../proto/index.ts"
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
  isObject,
  pairHello,
  parseMsg2,
  resumeHello,
  serializeMsg1Pair,
  serializeMsg1Resume,
  type DeviceHello,
  type Msg2,
} from "../proto/wire.ts"
import {
  forgetDeviceKey,
  getDeviceKey,
  saveHostKeepOthers,
  saveHostReplacing,
  updateHostName,
  type HostRecord,
  type PairingRef,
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
  /** The relay is over a limit of the Host's (4413). */
  | "over_limit"
  /** The relay limits how fast this address connects (4429). */
  | "rate_limited"
  | "protocol"
  /** msg2's identity is not the link's hostId (protocol §9.2). */
  | "host_identity"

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
  /**
   * A relay that has the Host refused this device for one of the Host's
   * limits: concurrent connections (4413), or its device list there (4403
   * while other relays say the Host is not on them, see `pickResumeError`).
   */
  | "over_limit"
  /** The relay limits how fast this address connects (4429). */
  | "rate_limited"
  | "protocol"

export class ResumeError extends Error {
  readonly code: ResumeErrorCode
  readonly closeCode: number | null
  /** The Host itself said `auth.fail` (not just one relay's gate). */
  readonly fromHost: boolean
  /**
   * Upper bound for the delay before the next attempt, when the usual
   * backoff would be too slow: the Host was offline shortly after a tunnel
   * dropped, so it is most likely moving to another relay. Set by
   * `resume()`; null means the normal backoff applies.
   */
  retryCapMs: number | null = null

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
  /**
   * The stored pairing with another computer that the new one may replace
   * (the user agreed). Any other computer's pairing stored by then (another
   * tab paired meanwhile) is only replaced after `confirmReplace`.
   */
  replaces?: PairingRef | null
  /**
   * Asks whether to replace `stored`, another computer's pairing that
   * appeared while this one was approved. Without it, or on false, the
   * pairing fails and `stored` stays.
   */
  confirmReplace?: (stored: HostRecord) => Promise<boolean>
  /** Keep any already paired computers at this origin instead of replacing them. */
  keepExisting?: boolean
  /** The new pairing was stored over another computer's `previous`. */
  onReplaced?: (previous: HostRecord) => void
}

export interface ResumeOptions {
  signal?: AbortSignal
  onPhase?: (phase: TunnelPhase) => void
  /**
   * The Shell page's origin (`location.origin`). On a SpaceRing per-host
   * page (`https://<hostId>.<shellDomain>`) it enables the directory
   * lookup when none of the stored relays finds the Host.
   */
  pageOrigin?: string
}

/** Timeouts of the handshake phase and liveness; tests shorten them. */
export const clientTimings: {
  staggerMs: number
  acceptTimeoutMs: number
  msg2TimeoutMs: number
  pendingTimeoutMs: number
  approvalTimeoutMs: number
  readyTimeoutMs: number
  /** After a tunnel drops, "host offline" retries are capped this long. */
  dropRetryWindowMs: number
  /** The cap for those retries. */
  dropRetryCapMs: number
  /** At most one directory lookup this often. */
  directoryIntervalMs: number
  directoryTimeoutMs: number
  tunnel: TunnelTimings
} = {
  staggerMs: PAIR_RELAY_STAGGER_MS,
  acceptTimeoutMs: ACCEPT_TIMEOUT_MS,
  msg2TimeoutMs: 20_000,
  pendingTimeoutMs: 20_000,
  // The Host gives its user 5 minutes; allow for clocks and delivery.
  approvalTimeoutMs: PAIR_APPROVAL_TIMEOUT_MS + 30_000,
  readyTimeoutMs: 20_000,
  // A Host moving to another relay is back within about 35 s.
  dropRetryWindowMs: 120_000,
  dropRetryCapMs: 5_000,
  directoryIntervalMs: 60_000,
  directoryTimeoutMs: 5_000,
  tunnel: {},
}

// ---------------------------------------------------------------------------
// Liveness of the tunnels built here.

function initialPageVisible(): boolean {
  return (
    typeof document === "undefined" || document.visibilityState !== "hidden"
  )
}

/** Tunnels from `pair()`/`resume()` that have not ended yet. */
const liveTunnels = new Set<Tunnel>()
let pageVisible = initialPageVisible()
/** When a ready tunnel was last lost (not closed by its owner). */
let lastDropAt: number | null = null
/** When the relay directory was last consulted. */
let lastDirectoryAt: number | null = null

/**
 * The page became visible or hidden: switches the heartbeat cadence of
 * every tunnel, tells the Host (`presence`), and on becoming visible
 * probes the tunnel, since a phone waking up often holds a dead one.
 * Hiding the page again cancels a probe still waiting.
 */
export function setPageVisible(visible: boolean): void {
  if (visible === pageVisible) return
  pageVisible = visible
  for (const tunnel of liveTunnels) {
    tunnel.setVisible(visible)
    if (visible) tunnel.probe()
  }
}

/**
 * Checks that the tunnel still works (back online, page restored from the
 * back/forward cache): a PING that must be answered within 5 s, or the
 * tunnel closes and its owner reconnects at once.
 */
export function probe(): void {
  for (const tunnel of liveTunnels) tunnel.probe()
}

/** Forgets the liveness and directory history (tests). */
export function resetClientState(): void {
  pageVisible = initialPageVisible()
  lastDropAt = null
  lastDirectoryAt = null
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

/** msg2's identity is not the hostId we connect to (protocol §9.2). */
class HostIdentityError extends Error {
  constructor(message: string) {
    super(message)
    this.name = "HostIdentityError"
  }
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
    await checkHostIdentity(p.hostId, p.hostNoisePk, msg2)
    return { conn, hs, msg2 }
  } catch (e) {
    const protocol = e instanceof ProtoError || e instanceof HostIdentityError
    conn.close(protocol ? 4400 : 1000, "")
    throw e
  } finally {
    ctx.signal.removeEventListener("abort", onAbort)
  }
}

/**
 * The hostId (from the link or the stored record) names the Host's Ed25519
 * identity, the Noise key is only what the link says. msg2 must carry that
 * identity and its signature over the Noise key, or a forged link could
 * pass some other computer off under this page's hostId.
 */
async function checkHostIdentity(
  hostId: string,
  hostNoisePk: Uint8Array,
  msg2: Msg2
): Promise<void> {
  let hostPk: Uint8Array
  let sig: Uint8Array
  try {
    hostPk = b64uDecodeLen(msg2.hostPk, 32)
    sig = b64uDecodeLen(msg2.noiseSig, 64)
  } catch {
    throw new HostIdentityError("malformed host identity")
  }
  if ((await hostIdFromPk(hostPk)) !== hostId) {
    throw new HostIdentityError("the host key does not match the host id")
  }
  if (!(await verifyNoiseBinding(hostPk, hostNoisePk, sig))) {
    throw new HostIdentityError("the host key did not sign the Noise key")
  }
}

function newTunnel(hostId: string, h: Handshaken): Tunnel {
  const tunnel: Tunnel = new Tunnel(h.conn, h.hs.transport, {
    ...clientTimings.tunnel,
    hostId,
    hostVersion: h.msg2.hostVersion,
    buildId: h.msg2.buildId,
    hostName: h.msg2.hostName,
    visible: pageVisible,
    onEnd: (dropped) => {
      liveTunnels.delete(tunnel)
      if (dropped) lastDropAt = Date.now()
    },
  })
  if (!tunnel.isClosed) liveTunnels.add(tunnel)
  return tunnel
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
  // Every relay reaches the same Host: one wrong identity means the link
  // itself is bad, whatever the other relays answered.
  "host_identity",
  "superseded",
  "gate_rejected",
  // A limit says more than another relay's "not here": with 4413 the Host
  // is online, and a rate limit is why this attempt got nowhere.
  "over_limit",
  "rate_limited",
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
      case "over_limit":
        return new PairingError("over_limit", e.message, closeCode)
      case "rate_limited":
        return new PairingError("rate_limited", e.message, closeCode)
      case "protocol":
        return new PairingError("protocol", e.message, closeCode)
      default:
        return new PairingError("unreachable", e.message, closeCode)
    }
  }
  if (e instanceof HostIdentityError) {
    return new PairingError("host_identity", e.message)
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
    // This Host's own key: pairing over another Host's pairing (one Host per
    // self-hosted page) does not hand the new Host the old one's key.
    deviceKey = await getDeviceKey(payload.hostId)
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
    if (opts.keepExisting) {
      await saveHostKeepOthers(record)
    } else {
      let replaces = opts.replaces ?? null
      for (;;) {
        const { stored, previous } = await saveHostReplacing(record, replaces)
        if (stored) {
          if (previous && previous.hostId !== record.hostId) {
            // Its pairing is gone, so is any use for its key.
            forgetDeviceKey(previous.hostId).catch((e: unknown) =>
              console.error("[relay-shell] dropping the old key failed", e)
            )
            try {
              opts.onReplaced?.(previous)
            } catch (e) {
              console.error("[relay-shell] onReplaced failed", e)
            }
          }
          break
        }
        const confirmed = previous
          ? ((await opts.confirmReplace?.(previous)) ?? false)
          : false
        if (signal?.aborted) throw abortReason(signal)
        if (!confirmed) {
          throw new PairingError("denied", "another pairing is stored here")
        }
        replaces = previous
      }
    }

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
      case "over_limit":
        return new ResumeError("over_limit", e.message, closeCode)
      case "rate_limited":
        return new ResumeError("rate_limited", e.message, closeCode)
      case "protocol":
        return new ResumeError("protocol", e.message, closeCode)
      // Draining (4503), timeouts, network errors: another relay may do.
      default:
        return new ResumeError("unreachable", e.message, closeCode)
    }
  }
  // Only the holder of the stored Noise key can answer msg2, so a wrong
  // identity there is the Host's own fault, not a relay's.
  if (e instanceof ProtoError || e instanceof HostIdentityError) {
    return new ResumeError("protocol", e.message)
  }
  if (e instanceof TunnelError) {
    if (e.code === "closed" && e.closeCode === 4403) {
      return new ResumeError("unknown_device", e.message, 4403)
    }
    if (e.code === "closed" && e.closeCode === 4400) {
      return new ResumeError("protocol", e.message, 4400)
    }
    if (e.code === "closed" && e.closeCode === 4413) {
      return new ResumeError("over_limit", e.message, 4413)
    }
    if (e.code === "closed" && e.closeCode === 4429) {
      return new ResumeError("rate_limited", e.message, 4429)
    }
    return new ResumeError("unreachable", e.message, e.closeCode ?? undefined)
  }
  return new ResumeError("unreachable", errorMessage(e))
}

/**
 * A relay can refuse a device it does not list although the Host knows it
 * (each relay only gets the devices within its own quota), so only the
 * Host's own `auth.fail`, or every relay refusing, means "pair again".
 *
 * Only a relay the Host is on can tell more than "not here" (4404): any
 * other relay of the list says that, whatever is wrong. So the Host's
 * relay saying it is over a limit (4413) or refusing the device (4403),
 * and any relay's rate limit (4429), go before "host offline": a device
 * beyond the Host's connection or device limit there would otherwise read
 * "your computer is offline" for as long as it tries.
 */
function pickResumeError(mapped: ResumeError[]): ResumeError {
  const fromHost = mapped.find((m) => m.fromHost)
  if (fromHost) return fromHost
  if (mapped.length > 0 && mapped.every((m) => m.code === "unknown_device")) {
    return mapped[0]
  }
  for (const code of ["over_limit", "rate_limited"] as const) {
    const hit = mapped.find((m) => m.code === code)
    if (hit) return hit
  }
  const refused = mapped.find((m) => m.code === "unknown_device")
  if (refused) {
    // Not every relay refused, so the device is known; the relays that have
    // the Host leave it out of their own device list (its quota there).
    return new ResumeError(
      "over_limit",
      `a relay with the host refused the device: ${refused.message}`,
      refused.closeCode ?? undefined
    )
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
    deviceKey = await getDeviceKey(record.hostId)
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
  let tunnel: Tunnel
  if (race.ok) {
    tunnel = race.value
  } else {
    const answers = race.errors.map(toResumeError)
    const err = pickResumeError(answers)
    const found = await resumeViaDirectory(record, params, answers, opts)
    if (!(found instanceof Tunnel)) {
      const final = found ?? err
      final.retryCapMs = retryCap(final)
      opts.onPhase?.("closed")
      throw final
    }
    tunnel = found
  }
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

/**
 * Right after a tunnel dropped, a Host that is offline is most likely
 * moving to another relay (about 35 s): retry often enough to catch it.
 */
function retryCap(err: ResumeError): number | null {
  if (err.code !== "host_offline" || lastDropAt === null) return null
  const since = Date.now() - lastDropAt
  return since < clientTimings.dropRetryWindowMs
    ? clientTimings.dropRetryCapMs
    : null
}

// ---------------------------------------------------------------------------
// Last resort: the relay directory.

/** The directory holds at most this many nodes, so none is left out. */
const DIRECTORY_MAX_NODES = 64
const DIRECTORY_MAX_BYTES = 65_536
const DIRECTORY_BATCH = 4

function originKey(url: string): string {
  try {
    return normalizeOrigin(url)
  } catch {
    return url
  }
}

/**
 * The relays a SpaceRing directory (`GET /__relay/regions`) lists for the
 * page `pageHost` (`<hostId>.<shellDomain>`): https nodes whose host name
 * ends with the page's parent domain (the page host without its first two
 * labels), at most 64, the nodes of the page's own region first.
 */
export function directoryRelays(doc: unknown, pageHost: string): LinkRelay[] {
  const labels = pageHost.toLowerCase().split(".")
  // `<hostId>.<region>.<parent>`, the parent having at least two labels.
  if (labels.length < 4 || !isObject(doc) || !Array.isArray(doc.regions)) {
    return []
  }
  const shellDomain = labels.slice(1).join(".")
  const suffix = `.${labels.slice(2).join(".")}`
  const own: LinkRelay[] = []
  const others: LinkRelay[] = []
  const seen = new Set<string>()
  for (const region of doc.regions) {
    if (!isObject(region) || !Array.isArray(region.nodes)) continue
    const target = region.shellDomain === shellDomain ? own : others
    for (const node of region.nodes) {
      if (seen.size >= DIRECTORY_MAX_NODES) break
      const relay = directoryNode(node, suffix)
      if (!relay || seen.has(relay.url)) continue
      seen.add(relay.url)
      target.push(relay)
    }
  }
  return [...own, ...others]
}

function directoryNode(node: unknown, suffix: string): LinkRelay | null {
  if (!isObject(node) || typeof node.url !== "string") return null
  const url = node.url
  // A valid directory lists canonical origins only: anything else is
  // skipped rather than repaired.
  if (!url.startsWith("https://")) return null
  let host: string
  try {
    if (normalizeOrigin(url) !== url) return null
    host = new URL(url).hostname
  } catch {
    return null
  }
  if (!host.endsWith(suffix)) return null
  const id = typeof node.id === "string" ? node.id : host
  return { id: `srn-${id}`, url }
}

/** The page's directory, or null when there is none (own relays: 404). */
async function fetchDirectory(
  pageOrigin: string,
  signal?: AbortSignal
): Promise<unknown> {
  const controller = new AbortController()
  const onAbort = () => controller.abort()
  signal?.addEventListener("abort", onAbort)
  const timer = setTimeout(onAbort, clientTimings.directoryTimeoutMs)
  try {
    const res = await fetch(new URL("/__relay/regions", pageOrigin).href, {
      cache: "no-store",
      credentials: "omit",
      redirect: "error",
      signal: controller.signal,
    })
    if (!res.ok) return null
    const text = await res.text()
    if (text.length > DIRECTORY_MAX_BYTES) return null
    return JSON.parse(text) as unknown
  } catch {
    return null
  } finally {
    clearTimeout(timer)
    signal?.removeEventListener("abort", onAbort)
  }
}

/**
 * The stored relays are a short list: a Host pushed off it by repeated
 * failures, or nodes added while this device was away, leave every entry
 * answering "host offline". On a SpaceRing per-host page, ask the page's
 * own origin for the whole directory and try the nodes not tried yet, in
 * batches, the page's region first. Once connected, the Host sends a fresh
 * `relays.update` as after any resume.
 *
 * Only worth it when some relay said "not here" (4404) or could not be
 * reached: the Host's `auth.fail` and every relay refusing the device mean
 * it was removed, and limits and protocol errors are not about where the
 * Host is. A relay with the Host refusing the device (its quota there) does
 * not stop the lookup: another node may take it.
 *
 * Returns the tunnel, the Host's own refusal met on the way, or null.
 */
async function resumeViaDirectory(
  record: HostRecord,
  params: HandshakeParams,
  answers: ResumeError[],
  opts: ResumeOptions
): Promise<Tunnel | ResumeError | null> {
  if (answers.some((m) => m.fromHost)) return null
  const elsewhere = answers.some(
    (m) => m.code === "host_offline" || m.code === "unreachable"
  )
  if (!elsewhere) return null
  // A hidden page does not go looking: nobody waits for it, and a phone's
  // background tabs would keep the directory busy for nothing.
  if (!pageVisible) return null
  const { pageOrigin, signal } = opts
  if (pageOrigin === undefined) return null
  let pageHost: string
  try {
    pageHost = new URL(pageOrigin).hostname
  } catch {
    return null
  }
  if (!isHostId(pageHost.split(".")[0])) return null
  const now = Date.now()
  if (
    lastDirectoryAt !== null &&
    now - lastDirectoryAt < clientTimings.directoryIntervalMs
  ) {
    return null
  }
  lastDirectoryAt = now

  const doc = await fetchDirectory(pageOrigin, signal)
  if (signal?.aborted) throw abortReason(signal)
  if (doc === null) return null
  const tried = new Set(record.relays.map((r) => originKey(r.url)))
  const relays = directoryRelays(doc, pageHost).filter((r) => !tried.has(r.url))
  for (let i = 0; i < relays.length; i += DIRECTORY_BATCH) {
    const race = await raceRelays(
      relays.slice(i, i + DIRECTORY_BATCH),
      (relay, ctx) => resumeOnRelay(relay, ctx, params),
      (late) => late.abort(1000, ""),
      signal
    )
    if (race.ok) return race.value
    const refused = race.errors.map(toResumeError).find((m) => m.fromHost)
    if (refused) return refused
  }
  return null
}
