/**
 * Tells the computer about this browser's new push subscription after the
 * browser replaced the old one (`pushsubscriptionchange`, `sw/push.ts`).
 *
 * The worker only records the change: the computer is reached through a
 * Shell page's tunnel, so the page does the rest once its tunnel is ready.
 * It asks the computer whether this device takes push at all (and with which
 * settings), then hands it the browser's current subscription with those
 * same settings, the way the App does when push is turned on. The mark stays
 * when the computer could not be asked, so the next ready tunnel tries again.
 */
import { b64uDecode, b64uEncode, utf8Encode } from "../proto/bytes.ts"
import type { TunnelRequest, TunnelResponse } from "../tunnel/client.ts"

/** A call answered by the computer: HTTP status and the parsed JSON body. */
export interface HostAnswer {
  status: number
  body: unknown
}

export interface PushSubscriptionLike {
  readonly endpoint: string
  getKey(name: "p256dh" | "auth"): ArrayBuffer | null
}

export interface PushManagerLike {
  getSubscription(): Promise<PushSubscriptionLike | null>
  subscribe(options: {
    userVisibleOnly: boolean
    applicationServerKey: Uint8Array
  }): Promise<PushSubscriptionLike>
}

export interface PushResyncDeps {
  /** The worker's mark (`store/push-resync.ts`), or null. */
  mark(): Promise<number | null>
  clear(mark: number): Promise<void>
  /** `POST /api/<command>` on the computer; rejects when it cannot be asked. */
  call(command: string, args: Record<string, unknown>): Promise<HostAnswer>
  /** The push manager of the Shell's worker, or null (no Push API). */
  pushManager(): Promise<PushManagerLike | null>
}

/**
 * `idle`: nothing to report. `done`: reported, or nothing can be (push is
 * off on the computer, the browser refuses): the mark is cleared. `retry`:
 * the computer could not be asked; the mark stays.
 */
export type PushResyncOutcome = "idle" | "done" | "retry"

interface PushSettings {
  events: string[]
  hideContent: boolean
}

/** The settings of a subscribed device from `push_get_status`, or null. */
function subscribedSettings(body: unknown): PushSettings | null {
  if (typeof body !== "object" || body === null) return null
  const b = body as Record<string, unknown>
  if (b.subscribed !== true || !Array.isArray(b.events)) return null
  const events = b.events.filter((e): e is string => typeof e === "string")
  return { events, hideContent: b.hideContent === true }
}

function vapidKey(body: unknown): Uint8Array | null {
  if (typeof body !== "object" || body === null) return null
  const key = (body as Record<string, unknown>).key
  if (typeof key !== "string") return null
  try {
    return b64uDecode(key)
  } catch {
    return null
  }
}

/** The computer is down or busy: worth asking again later. */
function retryable(answer: HostAnswer): boolean {
  return answer.status >= 500
}

class Retry extends Error {}

async function ask(
  deps: PushResyncDeps,
  command: string,
  args: Record<string, unknown> = {}
): Promise<HostAnswer> {
  let answer: HostAnswer
  try {
    answer = await deps.call(command, args)
  } catch {
    throw new Retry(command)
  }
  if (retryable(answer)) throw new Retry(command)
  return answer
}

/** The browser's subscription, made anew under the computer's key if gone. */
async function currentSubscription(
  deps: PushResyncDeps,
  manager: PushManagerLike
): Promise<PushSubscriptionLike | null> {
  const existing = await manager.getSubscription().catch(() => null)
  if (existing) return existing
  const answer = await ask(deps, "push_vapid_key")
  const key = answer.status < 300 ? vapidKey(answer.body) : null
  if (!key) return null
  try {
    return await manager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: key,
    })
  } catch {
    // Notifications were turned off for this site, say.
    return null
  }
}

async function report(deps: PushResyncDeps): Promise<void> {
  const status = await ask(deps, "push_get_status")
  // A computer without push (an older one: 404) or one that says this
  // device is not subscribed (turned off meanwhile) needs nothing.
  const settings = status.status < 300 ? subscribedSettings(status.body) : null
  if (!settings) return
  const manager = await deps.pushManager().catch(() => null)
  if (!manager) return
  const subscription = await currentSubscription(deps, manager)
  if (!subscription) return
  const p256dh = subscription.getKey("p256dh")
  const auth = subscription.getKey("auth")
  if (!p256dh || !auth) return
  // Whatever the answer, there is nothing better to send next time.
  await ask(deps, "push_subscribe", {
    endpoint: subscription.endpoint,
    p256dh: b64uEncode(new Uint8Array(p256dh)),
    auth: b64uEncode(new Uint8Array(auth)),
    events: settings.events,
    hideContent: settings.hideContent,
  })
}

/** Reports the subscription if the worker marked it changed. Never rejects. */
export async function resyncPush(
  deps: PushResyncDeps
): Promise<PushResyncOutcome> {
  const mark = await deps.mark().catch(() => null)
  if (mark === null) return "idle"
  try {
    await report(deps)
  } catch (e) {
    if (e instanceof Retry) return "retry"
    // Anything else would fail the same way next time.
  }
  await deps.clear(mark).catch(() => undefined)
  return "done"
}

const RETRY_BASE_MS = 30_000
const RETRY_MAX_MS = 10 * 60_000

/**
 * Delay before retrying a report the computer did not answer, after
 * `failures` such reports in a row: 30 s doubling up to 10 min, ±20 %
 * jitter.
 */
export function pushResyncDelay(
  failures: number,
  random: () => number = Math.random
): number {
  const exp = Math.min(Math.max(failures, 0), 5)
  const base = Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** exp)
  return Math.round(base * (0.8 + 0.4 * random()))
}

// ---------------------------------------------------------------------------
// Calls through the tunnel.

/** A Host call gives up after this long; the next ready tunnel retries. */
const CALL_TIMEOUT_MS = 30_000

export interface CallTunnel {
  fetch(req: TunnelRequest): Promise<TunnelResponse>
}

/**
 * `POST /api/<command>` with a JSON body through `tunnel`, as the App's web
 * transport sends it. The tunnel tells the computer which device asks.
 */
export async function tunnelCall(
  tunnel: CallTunnel,
  command: string,
  args: Record<string, unknown>
): Promise<HostAnswer> {
  const bytes = utf8Encode(JSON.stringify(args))
  const abort = new AbortController()
  const timer = setTimeout(() => abort.abort(), CALL_TIMEOUT_MS)
  try {
    const res = await tunnel.fetch({
      method: "POST",
      path: `/api/${command}`,
      query: "",
      headers: [
        ["content-type", "application/json"],
        ["content-length", String(bytes.byteLength)],
        ["x-requested-with", "XMLHttpRequest"],
      ],
      body: new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(bytes)
          controller.close()
        },
      }),
      signal: abort.signal,
    })
    const text = res.body ? await new Response(res.body).text() : ""
    let body: unknown = null
    try {
      body = text === "" ? null : (JSON.parse(text) as unknown)
    } catch {
      // Not JSON: only the status counts.
    }
    return { status: res.status, body }
  } finally {
    clearTimeout(timer)
  }
}

/** The push manager of the worker serving this page, or null. */
export async function browserPushManager(): Promise<PushManagerLike | null> {
  if (typeof navigator === "undefined" || !("serviceWorker" in navigator)) {
    return null
  }
  const registration = await navigator.serviceWorker.getRegistration()
  // No `PushManager` at all in some browsers (Safari tabs on iOS).
  const manager = registration?.pushManager
  if (!manager) return null
  return {
    getSubscription: () => manager.getSubscription(),
    subscribe: (options) =>
      manager.subscribe({
        userVisibleOnly: options.userVisibleOnly,
        applicationServerKey: new Uint8Array(options.applicationServerKey),
      }),
  }
}
