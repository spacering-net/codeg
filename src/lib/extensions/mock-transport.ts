/**
 * A programmable fake backend for tests: every extension test goes through it
 * instead of mocking `fetch` or Tauri (`conventions-frontend.md` §5).
 *
 * It implements `Transport` and records every call. A test presets what each
 * command answers or how it fails, holds an answer to control ordering,
 * pushes events (seq-numbered contribution deltas included), holds
 * subscriptions until it says they are live, and fires reconnects.
 *
 * Install it as `@/lib/transport` for the module under test:
 *
 * ```ts
 * import { createMockTransport, type MockTransport } from "@/lib/extensions/mock-transport"
 *
 * vi.mock("@/lib/transport", async () =>
 *   (await import("@/lib/extensions/mock-transport")).mockTransportModule()
 * )
 *
 * let backend: MockTransport
 * beforeEach(() => {
 *   backend = createMockTransport() // also becomes the installed one
 *   backend.answer("extensions_list", [])
 * })
 * ```
 *
 * `@/lib/platform` (`subscribe`, `onTransportReconnect`) reads
 * `@/lib/transport`, so it follows the mock without a mock of its own.
 *
 * This file imports nothing at runtime from `@/lib/transport` (it replaces
 * it), only types.
 */

import type {
  CallOptions,
  Transport,
  UnsubscribeFn,
} from "@/lib/transport/types"

import type {
  ContributionDelta,
  ContributionsChanged,
  DeltaChange,
  ExtError,
  InstanceId,
} from "./types.gen"

/** One recorded `call`. */
export interface MockCall {
  command: string
  args: Record<string, unknown>
  options?: CallOptions
}

/** A preset answer: a value, or a function of the call's arguments. A
 *  function may return a promise and may throw to reject. */
export type MockAnswer =
  | unknown
  | ((args: Record<string, unknown>, call: MockCall) => unknown)

/** Which transport the fake stands for: the error shapes and the
 *  `isDesktop()` / remote answers differ (code map §1). */
export type MockTransportMode = "tauri" | "web" | "remote"

export interface MockTransportOptions {
  /** Default `"tauri"`. */
  mode?: MockTransportMode
  /** Hold every `subscribe()` until {@link MockTransport.releaseSubscriptions}. */
  holdSubscriptions?: boolean
  /** Make it the installed transport (default `true`). */
  install?: boolean
}

/** A call held by {@link MockTransport.defer}, settled by the test. */
export interface DeferredAnswer {
  /** Whether the call arrived yet. */
  readonly called: boolean
  /** The call, once it arrived. */
  readonly call: MockCall | null
  resolve(value?: unknown): void
  reject(error: unknown): void
}

type Rule =
  | { kind: "answer"; answer: MockAnswer }
  | { kind: "fail"; error: unknown }
  | { kind: "defer"; deferred: DeferredSlot }

interface DeferredSlot {
  call: MockCall | null
  settle:
    | ((
        outcome: { ok: true; value: unknown } | { ok: false; error: unknown }
      ) => void)
    | null
  early: { ok: true; value: unknown } | { ok: false; error: unknown } | null
}

interface HeldSubscription {
  release: () => void
}

export class MockTransport implements Transport {
  /** Every call, in order. */
  readonly calls: MockCall[] = []
  mode: MockTransportMode

  private readonly persistent = new Map<string, Rule>()
  private readonly once = new Map<string, Rule[]>()
  private readonly listeners = new Map<
    string,
    Set<(payload: unknown) => void>
  >()
  private readonly reconnectCallbacks = new Set<() => void>()
  private readonly readyCallbacks = new Set<() => void>()
  private readonly held: HeldSubscription[] = []
  private holding: boolean
  /** Listeners of `onActiveTransportChange` (via {@link mockTransportModule}). */
  readonly transportChangeListeners = new Set<() => void>()
  destroyed = false

  constructor(options: MockTransportOptions = {}) {
    this.mode = options.mode ?? "tauri"
    this.holding = options.holdSubscriptions ?? false
  }

  // ---- programming --------------------------------------------------------

  /** Answer every call of `command` with `answer` (until changed). */
  answer(command: string, answer: MockAnswer): this {
    this.persistent.set(command, { kind: "answer", answer })
    return this
  }

  /** Answer the next call of `command` (queued before the persistent one). */
  answerOnce(command: string, answer: MockAnswer): this {
    this.queue(command, { kind: "answer", answer })
    return this
  }

  /** Reject every call of `command` with `error` (a raw rejection value:
   *  a string on Tauri, an `AppCommandError` object on Web). */
  fail(command: string, error: unknown): this {
    this.persistent.set(command, { kind: "fail", error })
    return this
  }

  /** Reject the next call of `command`. */
  failOnce(command: string, error: unknown): this {
    this.queue(command, { kind: "fail", error })
    return this
  }

  /** Hold the next call of `command` until the test settles it. */
  defer(command: string): DeferredAnswer {
    const slot: DeferredSlot = { call: null, settle: null, early: null }
    this.queue(command, { kind: "defer", deferred: slot })
    const settle = (
      outcome: { ok: true; value: unknown } | { ok: false; error: unknown }
    ) => {
      if (slot.settle) slot.settle(outcome)
      else slot.early = outcome
    }
    return {
      get called() {
        return slot.call !== null
      },
      get call() {
        return slot.call
      },
      resolve: (value?: unknown) => settle({ ok: true, value }),
      reject: (error: unknown) => settle({ ok: false, error }),
    }
  }

  /** Drop every preset answer of `command`. */
  forget(command: string): this {
    this.persistent.delete(command)
    this.once.delete(command)
    return this
  }

  /** Drop all presets, recorded calls and listeners. */
  reset(): void {
    this.persistent.clear()
    this.once.clear()
    this.calls.length = 0
    this.listeners.clear()
    this.reconnectCallbacks.clear()
    this.readyCallbacks.clear()
    this.held.length = 0
  }

  private queue(command: string, rule: Rule): void {
    const list = this.once.get(command) ?? []
    list.push(rule)
    this.once.set(command, list)
  }

  // ---- inspection ---------------------------------------------------------

  /** The calls of one command, in order. */
  callsTo(command: string): MockCall[] {
    return this.calls.filter((call) => call.command === command)
  }

  /** The last call of `command`, or `undefined`. */
  lastCall(command: string): MockCall | undefined {
    const calls = this.callsTo(command)
    return calls[calls.length - 1]
  }

  /** The command names called, in order. */
  commands(): string[] {
    return this.calls.map((call) => call.command)
  }

  /** How many live handlers `event` has. */
  listenerCount(event: string): number {
    return this.listeners.get(event)?.size ?? 0
  }

  // ---- events -------------------------------------------------------------

  /** Deliver `payload` to every live handler of `event`, synchronously. */
  emit(event: string, payload: unknown): void {
    for (const handler of [...(this.listeners.get(event) ?? [])]) {
      handler(payload)
    }
  }

  /** `extensions://delta`. */
  emitDelta(delta: ContributionDelta): void {
    this.emit("extensions://delta", delta)
  }

  /** `extensions://changed`. */
  emitChanged(changed: ContributionsChanged): void {
    this.emit("extensions://changed", changed)
  }

  /** Resolve every `subscribe()` held so far, and stop holding new ones. */
  releaseSubscriptions(): void {
    this.holding = false
    for (const held of this.held.splice(0)) held.release()
  }

  /** Hold `subscribe()` calls from now on. */
  holdSubscriptions(): void {
    this.holding = true
  }

  /** Fire the `onReconnect` callbacks (a Web or remote reconnect). */
  reconnect(): void {
    for (const callback of [...this.reconnectCallbacks]) callback()
  }

  /** Fire the `onReady` callbacks. */
  ready(): void {
    for (const callback of [...this.readyCallbacks]) callback()
  }

  /** Fire `onActiveTransportChange` listeners (a remote window swapped). */
  notifyTransportChanged(): void {
    for (const listener of [...this.transportChangeListeners]) listener()
  }

  // ---- Transport ----------------------------------------------------------

  async call<T>(
    command: string,
    args?: Record<string, unknown>,
    options?: CallOptions
  ): Promise<T> {
    const call: MockCall = {
      command,
      args: args ?? {},
      ...(options ? { options } : {}),
    }
    this.calls.push(call)
    const queued = this.once.get(command)
    const rule =
      queued && queued.length > 0
        ? queued.shift()
        : this.persistent.get(command)
    if (!rule) {
      throw new Error(`mock-transport: no answer for ${command}`)
    }
    switch (rule.kind) {
      case "fail":
        throw rule.error
      case "answer": {
        const { answer } = rule
        const value =
          typeof answer === "function"
            ? await (
                answer as (
                  args: Record<string, unknown>,
                  call: MockCall
                ) => unknown
              )(call.args, call)
            : answer
        return structuredCloneSafe(value) as T
      }
      case "defer": {
        const slot = rule.deferred
        slot.call = call
        const outcome = await new Promise<
          { ok: true; value: unknown } | { ok: false; error: unknown }
        >((resolve) => {
          if (slot.early) resolve(slot.early)
          else slot.settle = resolve
        })
        if (!outcome.ok) throw outcome.error
        return outcome.value as T
      }
    }
  }

  async subscribe<T>(
    event: string,
    handler: (payload: T) => void
  ): Promise<UnsubscribeFn> {
    const set = this.listeners.get(event) ?? new Set()
    this.listeners.set(event, set)
    const wrapped = handler as (payload: unknown) => void
    const unsubscribe = () => {
      set.delete(wrapped)
    }
    if (!this.holding) {
      set.add(wrapped)
      return unsubscribe
    }
    return new Promise<UnsubscribeFn>((resolve) => {
      this.held.push({
        release: () => {
          set.add(wrapped)
          resolve(unsubscribe)
        },
      })
    })
  }

  isDesktop(): boolean {
    return this.mode !== "web"
  }

  onReconnect(callback: () => void): UnsubscribeFn {
    this.reconnectCallbacks.add(callback)
    return () => {
      this.reconnectCallbacks.delete(callback)
    }
  }

  onReady(callback: () => void): UnsubscribeFn {
    this.readyCallbacks.add(callback)
    return () => {
      this.readyCallbacks.delete(callback)
    }
  }

  async waitForReady(): Promise<void> {}

  destroy(): void {
    this.destroyed = true
  }
}

/** Answers are copied, so a test's fixture is never mutated by the code
 *  under test (as a real transport deserializes a fresh value). */
function structuredCloneSafe(value: unknown): unknown {
  if (value === undefined || value === null || typeof value !== "object") {
    return value
  }
  return JSON.parse(JSON.stringify(value)) as unknown
}

let installed: MockTransport | null = null

/** A new fake backend; it becomes the installed one unless told not to. */
export function createMockTransport(
  options: MockTransportOptions = {}
): MockTransport {
  const transport = new MockTransport(options)
  if (options.install ?? true) installed = transport
  return transport
}

/** Make `transport` the one {@link mockTransportModule} hands out. */
export function installMockTransport(transport: MockTransport): void {
  installed = transport
}

/** The installed fake; throws when a test forgot to create one. */
export function currentMockTransport(): MockTransport {
  if (!installed) {
    throw new Error("mock-transport: call createMockTransport() first")
  }
  return installed
}

/**
 * A replacement for the whole `@/lib/transport` module, backed by the fake
 * `get()` returns (default: the installed one). Every export of the real
 * module is present, so code importing any of them keeps loading.
 */
export function mockTransportModule(
  get: () => MockTransport = currentMockTransport
): Record<string, unknown> {
  return {
    getTransport: () => get(),
    getShellTransport: () => get(),
    isDesktop: () => get().mode !== "web",
    isRemoteDesktopMode: () => get().mode === "remote",
    getActiveRemoteConnectionId: () => (get().mode === "remote" ? 1 : null),
    getServerBaseUrl: () => "http://127.0.0.1:3080",
    onActiveTransportChange: (listener: () => void) => {
      const transport = get()
      transport.transportChangeListeners.add(listener)
      return () => {
        transport.transportChangeListeners.delete(listener)
      }
    },
    configureRemoteDesktopTransport: () => {},
    clearRemoteDesktopTransport: () => {},
    notifyRemoteDesktopUnauthorized: () => {},
    __resetTransportForTests: () => {},
  }
}

// ---------------------------------------------------------------------------
// Error shapes
// ---------------------------------------------------------------------------

/** The backend's `AppCommandError` body (Web), optionally carrying an
 *  extension error in `detail` as the extension commands do. */
export function appCommandError(
  code: string,
  message: string,
  ext?: ExtError
): { code: string; message: string; detail?: string } {
  return ext
    ? { code, message, detail: JSON.stringify(ext) }
    : { code, message }
}

/** What every `extensions_*` command rejects with while the switch is off. */
export function extensionsDisabledError(): {
  code: string
  message: string
  detail: string
} {
  return {
    code: "configuration_missing",
    message: "extensions are not enabled",
    detail: JSON.stringify({
      code: -32004,
      message: "extensions are not enabled",
      data: { extensionsDisabled: true },
    }),
  }
}

/** "No such command" as each transport says it (an older backend). */
export function unsupportedCommandError(
  command: string,
  mode: MockTransportMode
): unknown {
  switch (mode) {
    case "tauri":
      return `Command ${command} not found`
    case "web":
      return { code: "not_implemented", message: "HTTP 501" }
    case "remote":
      return {
        code: "network_error",
        message: "Remote returned HTTP 501 Not Implemented",
      }
  }
}

// ---------------------------------------------------------------------------
// Deltas
// ---------------------------------------------------------------------------

/** Numbers contribution deltas the way the backend does: one generation,
 *  `seq` strictly increasing from `after + 1`. */
export interface DeltaSequencer {
  readonly generation: string
  /** The last seq handed out. */
  readonly seq: number
  /** The next delta. */
  next(instance: InstanceId, change: DeltaChange): ContributionDelta
  /** Skip `count` seqs (to make a gap). */
  skip(count?: number): void
}

export function createDeltaSequencer(
  generation: string,
  after = 0
): DeltaSequencer {
  let seq = after
  return {
    generation,
    get seq() {
      return seq
    },
    next(instance, change) {
      seq += 1
      return { generation, seq, instance, change }
    },
    skip(count = 1) {
      seq += count
    },
  }
}
