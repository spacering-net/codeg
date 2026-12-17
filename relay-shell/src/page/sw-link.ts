/**
 * The page's side of the service worker: registration, the wait for control,
 * and the messages of the page ↔ worker protocol (described at the top of
 * `src/sw.ts`).
 */
import {
  SW_SCRIPT_URL,
  isObjectWithType,
  parseOpenConversation,
  type PageToSw,
  type SwFetchMessage,
  type SwReply,
} from "../sw/protocol.ts"

/** Wait this long for the worker to control the page, then reload once. */
const CONTROL_TIMEOUT_MS = 5_000
/** Registering and activating the worker (it precaches the Shell first). */
const ACTIVATE_TIMEOUT_MS = 30_000
const REPLY_TIMEOUT_MS = 10_000
/** A claim may navigate other tabs away first. */
const CLAIM_TIMEOUT_MS = 20_000
const RELOAD_FLAG = "codeg-relay:sw-reload"

export interface SwLinkHandlers {
  /** A request of the App for the tunnel (only sent to the owner). */
  onFetch(message: SwFetchMessage, port: MessagePort): void
  /** Another tab took over generation `gen`. */
  onRevoked(gen: number): void
  /** A new worker version took control of the page. */
  onControllerChange(): void
  /** A notification was clicked: open this conversation of `hostId`. */
  onOpenConversation(hostId: string, conversationId: number): void
}

/** The part of a registration `unsubscribePush` uses. */
export interface PushRegistration {
  readonly pushManager?: Pick<PushManager, "getSubscription"> | undefined
}

/**
 * Ends this browser's push subscription, if any. It was made with the
 * replaced computer's key and that computer keeps sending to it; the new
 * computer subscribes anew. Returns whether one was ended.
 */
export async function unsubscribePush(
  registration: PushRegistration | null
): Promise<boolean> {
  // No `PushManager` at all in some browsers (Safari tabs on iOS).
  const manager = registration?.pushManager
  if (!manager) return false
  try {
    const subscription = await manager.getSubscription()
    if (!subscription) return false
    return await subscription.unsubscribe()
  } catch {
    return false
  }
}

/** The parts of a worker and a registration `updateShellWorker` uses. */
export interface UpdatableWorker {
  readonly state: string
  addEventListener(type: "statechange", listener: () => void): void
  removeEventListener(type: "statechange", listener: () => void): void
}

export interface UpdatableRegistration {
  update(): Promise<unknown>
  readonly installing: UpdatableWorker | null
  readonly waiting: UpdatableWorker | null
}

function settledWorker(worker: UpdatableWorker): Promise<void> {
  return new Promise<void>((resolve) => {
    const check = () => {
      if (worker.state !== "activated" && worker.state !== "redundant") return
      worker.removeEventListener("statechange", check)
      resolve()
    }
    worker.addEventListener("statechange", check)
    check()
  })
}

/**
 * Looks for a new Shell version and, if there is one, waits (at most
 * `timeoutMs`) until it is active. `update()` settles once the new script is
 * fetched, before the new worker has precached the new Shell and taken over;
 * a reload in between would still be served the old Shell by the old worker.
 * Never rejects.
 */
export async function updateShellWorker(
  registration: UpdatableRegistration | null,
  timeoutMs: number
): Promise<void> {
  if (!registration) return
  try {
    await registration.update()
  } catch {
    // Offline or the relay is down: the next start checks again.
    return
  }
  const next = registration.installing ?? registration.waiting
  if (next) await within(settledWorker(next), timeoutMs)
}

export type StartResult = "ok" | "reloading" | "failed"
export type ClaimResult = { kind: "ok"; gen: number } | { kind: "busy" }

function readFlag(key: string): string | null {
  try {
    return sessionStorage.getItem(key)
  } catch {
    return null
  }
}

/** Whether the flag was written; storage may be disabled or full. */
function writeFlag(key: string, value: string | null): boolean {
  try {
    if (value === null) sessionStorage.removeItem(key)
    else sessionStorage.setItem(key, value)
    return true
  } catch {
    return false
  }
}

/**
 * Whether an automatic step this tab allows itself once per `intervalMs`
 * may run now; if it may, the run is recorded. Survives reloads of the tab.
 * A run that cannot be recorded is not allowed, or nothing would limit it.
 */
export function takeRateLimited(
  key: string,
  intervalMs: number,
  now: number = Date.now()
): boolean {
  const last = Number(readFlag(key) ?? Number.NaN)
  if (Number.isFinite(last) && last <= now && now - last < intervalMs) {
    return false
  }
  return writeFlag(key, String(now))
}

/** Reads and clears a one-shot flag set by this tab before a navigation. */
export function takeFlag(key: string): boolean {
  const set = readFlag(key) !== null
  if (set) writeFlag(key, null)
  return set
}

export function setFlag(key: string): void {
  writeFlag(key, "1")
}

function waitForController(
  container: ServiceWorkerContainer,
  timeoutMs: number
): Promise<boolean> {
  return new Promise<boolean>((resolve) => {
    const done = (value: boolean) => {
      clearTimeout(timer)
      container.removeEventListener("controllerchange", onChange)
      resolve(value)
    }
    const onChange = () => done(true)
    const timer = setTimeout(() => done(false), timeoutMs)
    container.addEventListener("controllerchange", onChange)
  })
}

/** `promise`, or `null` when it takes longer than `timeoutMs`. */
function within<T>(promise: Promise<T>, timeoutMs: number): Promise<T | null> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<null>((resolve) => {
    timer = setTimeout(() => resolve(null), timeoutMs)
  })
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer))
}

function isReply(value: unknown): value is SwReply {
  if (!isObjectWithType(value) || value.v !== 1) return false
  switch (value.type) {
    case "sw-ready":
      return (
        (value.gen === null || typeof value.gen === "number") &&
        typeof value.owner === "boolean"
      )
    case "claim-ok":
      return typeof value.gen === "number"
    case "claim-busy":
      return true
    default:
      return false
  }
}

function isPairs(value: unknown): value is [string, string][] {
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

const BODY_MODES: readonly unknown[] = ["none", "buffer", "stream"]

function isFetchMessage(value: unknown): value is SwFetchMessage {
  if (!isObjectWithType(value) || value.type !== "fetch") return false
  if (typeof value.gen !== "number" || typeof value.method !== "string") {
    return false
  }
  if (typeof value.path !== "string" || typeof value.query !== "string") {
    return false
  }
  if (!isPairs(value.headers) || !BODY_MODES.includes(value.body)) return false
  return value.bytes === null || value.bytes instanceof ArrayBuffer
}

export class SwLink {
  private readonly handlers: SwLinkHandlers
  private registration: ServiceWorkerRegistration | null = null

  constructor(handlers: SwLinkHandlers) {
    this.handlers = handlers
  }

  static supported(): boolean {
    return (
      typeof navigator !== "undefined" &&
      "serviceWorker" in navigator &&
      navigator.serviceWorker !== undefined
    )
  }

  /**
   * Registers the worker and waits until it controls this page, so that the
   * App frame created later is served by it. A page that stays uncontrolled
   * (a hard reload, a worker that activated late) is reloaded once. A
   * worker that does not activate in time counts as a failure.
   */
  async start(): Promise<StartResult> {
    const container = navigator.serviceWorker
    container.addEventListener("message", (event) => this.receive(event))
    // Messages a worker posted before this listener existed are queued
    // until now.
    container.startMessages()
    // A classic script (no `type: "module"`), scope `/`: the relay serves it
    // with `Service-Worker-Allowed: /`.
    const ready = await within(
      container.register(SW_SCRIPT_URL, { scope: "/" }).then((registration) => {
        this.registration = registration
        return container.ready
      }),
      ACTIVATE_TIMEOUT_MS
    )
    if (!ready) return "failed"
    if (!container.controller) {
      const claim: PageToSw = { type: "claim-clients", v: 1 }
      ready.active?.postMessage(claim)
      const controlled = await waitForController(container, CONTROL_TIMEOUT_MS)
      if (!controlled) {
        if (readFlag(RELOAD_FLAG) === null) {
          writeFlag(RELOAD_FLAG, "1")
          location.reload()
          return "reloading"
        }
        writeFlag(RELOAD_FLAG, null)
        return "failed"
      }
    }
    writeFlag(RELOAD_FLAG, null)
    container.addEventListener("controllerchange", () =>
      this.handlers.onControllerChange()
    )
    return "ok"
  }

  async hello(gen: number | null): Promise<{ owner: boolean }> {
    const reply = await this.request(
      { type: "shell-hello", v: 1, gen },
      REPLY_TIMEOUT_MS
    )
    if (reply.type !== "sw-ready") throw new Error("Unexpected reply")
    return { owner: reply.owner }
  }

  async claim(hostId: string, force: boolean): Promise<ClaimResult> {
    const reply = await this.request(
      { type: "claim", v: 1, hostId, force },
      CLAIM_TIMEOUT_MS
    )
    if (reply.type === "claim-ok") return { kind: "ok", gen: reply.gen }
    if (reply.type === "claim-busy") return { kind: "busy" }
    throw new Error("Unexpected reply")
  }

  hostBuild(gen: number, buildId: string): void {
    const message: PageToSw = { type: "host-build", v: 1, gen, buildId }
    this.worker().then(
      (worker) => worker.postMessage(message),
      () => {}
    )
  }

  /** Ends the push subscription of this origin (see `unsubscribePush`). */
  async unsubscribePush(): Promise<void> {
    let registration: ServiceWorkerRegistration | null = this.registration
    if (!registration) {
      registration = await navigator.serviceWorker.ready.catch(() => null)
    }
    await unsubscribePush(registration)
  }

  /**
   * Asks the browser for a new Shell version and waits until it is active
   * (see `updateShellWorker`), so that a reload right after gets it.
   */
  update(): Promise<void> {
    return updateShellWorker(this.registration, ACTIVATE_TIMEOUT_MS)
  }

  private async worker(): Promise<ServiceWorker> {
    const container = navigator.serviceWorker
    if (container.controller) return container.controller
    const ready = await container.ready
    if (ready.active) return ready.active
    throw new Error("No active service worker")
  }

  private async request(
    message: PageToSw,
    timeoutMs: number
  ): Promise<SwReply> {
    const worker = await this.worker()
    return new Promise<SwReply>((resolve, reject) => {
      const channel = new MessageChannel()
      const port = channel.port1
      const timer = setTimeout(() => {
        port.onmessage = null
        port.close()
        reject(new Error("The service worker did not answer"))
      }, timeoutMs)
      port.onmessage = (event: MessageEvent) => {
        clearTimeout(timer)
        port.onmessage = null
        port.close()
        const data: unknown = event.data
        if (isReply(data)) resolve(data)
        else reject(new Error("Malformed reply from the service worker"))
      }
      try {
        worker.postMessage(message, [channel.port2])
      } catch (err) {
        clearTimeout(timer)
        port.close()
        reject(err instanceof Error ? err : new Error(String(err)))
      }
    })
  }

  private receive(event: MessageEvent): void {
    const data: unknown = event.data
    // Whether or not this page owns: the bridge checks the computer.
    const open = parseOpenConversation(data)
    if (open) {
      this.handlers.onOpenConversation(open.hostId, open.conversationId)
      return
    }
    if (!isObjectWithType(data) || data.v !== 1) return
    if (data.type === "fetch") {
      const port = event.ports[0]
      if (!port) return
      if (!isFetchMessage(data)) {
        port.postMessage({ type: "fail", reason: "tunnel" })
        return
      }
      this.handlers.onFetch(data, port)
      return
    }
    if (data.type === "revoked" && typeof data.gen === "number") {
      this.handlers.onRevoked(data.gen)
    }
  }
}
