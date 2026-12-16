/**
 * The worker's half of one forwarded request: hands the request to the owner
 * Shell over a fresh `MessageChannel`, feeds it the request body on demand,
 * and turns the page's answer into a `Response` whose body is pulled from the
 * page one piece at a time (the pull is the backpressure: nothing is read
 * from the tunnel faster than the browser consumes it).
 */
import { SW_MAX_REQUEST_BODY } from "../proto/wire.ts"
import {
  buildHeaders,
  exceedsLimit,
  isForwardableStatus,
  responseHasNoBody,
} from "./body.ts"
import {
  RELAY_HEADER,
  isObjectWithType,
  ownedBuffer,
  type ExchangeFromSw,
  type PortLike,
  type SwFetchMessage,
} from "./protocol.ts"

/** No response head from the Host within this: 504. */
export const HEAD_TIMEOUT_MS = 60_000
/** How often a pending exchange checks that the owner Shell still exists. */
export const SHELL_WATCHDOG_MS = 10_000

export type ForwardBody =
  | { kind: "none" }
  | { kind: "buffer"; bytes: ArrayBuffer }
  | { kind: "stream"; stream: ReadableStream<Uint8Array> }

export interface ForwardInput {
  gen: number
  method: string
  path: string
  /** Without the leading `?`. */
  query: string
  headers: [string, string][]
  body: ForwardBody
}

export interface ForwardDeps {
  /** Posts the request to the owner Shell, transferring the page's port. */
  post(message: SwFetchMessage, transfer: Transferable[]): void
  /** A new channel: `port1` stays here, `port2` goes to the page. */
  channel(): { port1: PortLike; port2: Transferable }
  /** `FetchEvent.waitUntil`: keeps the worker alive until the body ends. */
  waitUntil(promise: Promise<unknown>): void
  /** Whether the owner Shell's window still exists. */
  shellAlive(): Promise<boolean>
  maxBody?: number
  headTimeoutMs?: number
  watchdogMs?: number
}

/** An answer the worker makes up itself, marked with `x-codeg-relay`. */
export function relayResponse(status: number, reason: string): Response {
  return new Response(`${status} ${reason}\n`, {
    status,
    headers: {
      "content-type": "text/plain; charset=utf-8",
      "cache-control": "no-store",
      [RELAY_HEADER]: reason,
    },
  })
}

function isArrayBuffer(value: unknown): value is ArrayBuffer {
  // Realm-independent: buffers cloned across a port may come from another
  // global in tests.
  return Object.prototype.toString.call(value) === "[object ArrayBuffer]"
}

function headerList(value: unknown): [string, string][] | null {
  if (!Array.isArray(value)) return null
  const out: [string, string][] = []
  for (const entry of value) {
    if (
      Array.isArray(entry) &&
      entry.length === 2 &&
      typeof entry[0] === "string" &&
      typeof entry[1] === "string"
    ) {
      out.push([entry[0], entry[1]])
    }
  }
  return out
}

export function forwardRequest(
  input: ForwardInput,
  deps: ForwardDeps
): Promise<Response> {
  const maxBody = deps.maxBody ?? SW_MAX_REQUEST_BODY
  const { port1: port, port2 } = deps.channel()

  return new Promise<Response>((resolve) => {
    let phase: "head" | "body" | "done" = "head"
    let endLife: () => void = () => {}
    deps.waitUntil(
      new Promise<void>((r) => {
        endLife = r
      })
    )

    const reader =
      input.body.kind === "stream" ? input.body.stream.getReader() : null
    let requestDone = reader === null
    let requestSent = 0
    let controller: ReadableStreamDefaultController<Uint8Array> | null = null
    let pullDone: (() => void) | null = null
    let headTimer: ReturnType<typeof setTimeout> | null = null
    let watchdog: ReturnType<typeof setInterval> | null = null

    const send = (message: ExchangeFromSw, transfer: Transferable[] = []) => {
      try {
        port.postMessage(message, transfer)
      } catch {
        // The page is gone; the watchdog ends the exchange.
      }
    }

    const finish = () => {
      if (phase === "done") return
      phase = "done"
      if (headTimer !== null) clearTimeout(headTimer)
      if (watchdog !== null) clearInterval(watchdog)
      port.onmessage = null
      if (!requestDone) {
        requestDone = true
        reader?.cancel().catch(() => {})
      }
      pullDone?.()
      pullDone = null
      endLife()
    }

    // Ends an exchange that has no response yet: the page drops the stream.
    const failBeforeHead = (response: Response) => {
      send({ type: "cancel" })
      resolve(response)
      finish()
    }

    // Ends an exchange whose response body is already flowing.
    const failBody = (reason: string) => {
      send({ type: "cancel" })
      controller?.error(new TypeError(reason))
      finish()
    }

    const pumpRequestBody = async () => {
      if (!reader || requestDone) {
        send({ type: "body-end" })
        return
      }
      let result: ReadableStreamReadResult<Uint8Array>
      try {
        result = await reader.read()
      } catch {
        // The browser gave up on the request (the page aborted it).
        requestDone = true
        send({ type: "body-error" })
        if (phase === "head") failBeforeHead(relayResponse(502, "aborted"))
        return
      }
      if (phase === "done") return
      if (result.done) {
        requestDone = true
        send({ type: "body-end" })
        return
      }
      requestSent += result.value.byteLength
      if (exceedsLimit(requestSent, maxBody)) {
        requestDone = true
        reader.cancel().catch(() => {})
        send({ type: "body-error" })
        if (phase === "head") failBeforeHead(relayResponse(413, "too-large"))
        else failBody("Request body too large")
        return
      }
      const data = ownedBuffer(result.value)
      send({ type: "body-chunk", data }, [data])
    }

    const onHead = (m: Record<string, unknown>) => {
      if (phase !== "head") return
      const status = m.status
      const headers = headerList(m.headers)
      if (!isForwardableStatus(status) || headers === null) {
        failBeforeHead(relayResponse(502, "bad-response"))
        return
      }
      const init: ResponseInit = { status, headers: buildHeaders(headers) }
      if (m.body !== true || responseHasNoBody(input.method, status)) {
        if (m.body === true) send({ type: "cancel" })
        resolve(new Response(null, init))
        finish()
        return
      }
      phase = "body"
      if (headTimer !== null) clearTimeout(headTimer)
      headTimer = null
      const stream = new ReadableStream<Uint8Array>({
        start(c) {
          controller = c
        },
        pull() {
          if (phase !== "body") return
          return new Promise<void>((done) => {
            pullDone = done
            send({ type: "pull" })
          })
        },
        cancel() {
          if (phase !== "body") return
          send({ type: "cancel" })
          finish()
        },
      })
      resolve(new Response(stream, init))
    }

    port.onmessage = (event: MessageEvent) => {
      const m: unknown = event.data
      if (!isObjectWithType(m) || phase === "done") return
      switch (m.type) {
        case "body-pull":
          void pumpRequestBody()
          return
        case "head":
          onHead(m)
          return
        case "fail":
          if (phase !== "head") return
          if (m.reason === "switched") {
            failBeforeHead(relayResponse(503, "switched"))
          } else {
            failBeforeHead(relayResponse(502, "tunnel"))
          }
          return
        case "chunk": {
          if (phase !== "body" || !controller) return
          if (!isArrayBuffer(m.data)) {
            failBody("Malformed chunk")
            return
          }
          controller.enqueue(new Uint8Array(m.data))
          const done = pullDone
          pullDone = null
          done?.()
          return
        }
        case "end":
          if (phase !== "body") return
          controller?.close()
          finish()
          return
        case "error":
          if (phase !== "body") return
          controller?.error(new TypeError("The tunnel failed"))
          finish()
          return
        default:
          return
      }
    }

    headTimer = setTimeout(() => {
      if (phase === "head") failBeforeHead(relayResponse(504, "timeout"))
    }, deps.headTimeoutMs ?? HEAD_TIMEOUT_MS)

    watchdog = setInterval(() => {
      deps.shellAlive().then(
        (alive) => {
          if (alive || phase === "done") return
          if (phase === "head") {
            resolve(relayResponse(502, "shell-gone"))
            finish()
          } else {
            failBody("The Shell went away")
          }
        },
        () => {}
      )
    }, deps.watchdogMs ?? SHELL_WATCHDOG_MS)

    const bytes = input.body.kind === "buffer" ? input.body.bytes : null
    const message: SwFetchMessage = {
      type: "fetch",
      v: 1,
      gen: input.gen,
      method: input.method,
      path: input.path,
      query: input.query,
      headers: input.headers,
      body: input.body.kind,
      bytes,
    }
    try {
      deps.post(message, bytes ? [port2, bytes] : [port2])
    } catch {
      resolve(relayResponse(502, "shell-gone"))
      finish()
    }
  })
}
