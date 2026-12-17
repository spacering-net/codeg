/**
 * The page's half of a request the service worker forwards (see the
 * protocol at the top of `src/sw.ts`): sends it through the tunnel, gives the
 * worker the response head, then one body piece per "pull". The request body
 * is pulled from the worker the same way, as the tunnel asks for it.
 */
import {
  isObjectWithType,
  ownedBuffer,
  type ExchangeFromPage,
  type PortLike,
  type SwFetchMessage,
} from "../sw/protocol.ts"
import type { TunnelRequest, TunnelResponse } from "../tunnel/client.ts"

export interface FetchTunnel {
  fetch(req: TunnelRequest): Promise<TunnelResponse>
}

export interface FetchServerDeps {
  /** The tunnel requests go through, or null while there is none. */
  tunnel(): FetchTunnel | null
  /** The generation this page owns, or null before it owns one. */
  gen(): number | null
  /** Response body bytes handed to the worker (progress while the App loads). */
  onBytes?(count: number): void
}

type BodyController = ReadableStreamDefaultController<Uint8Array>

interface Exchange {
  /** Ends the exchange because the tunnel (or the page) went away. */
  abort(): void
}

function isArrayBuffer(value: unknown): value is ArrayBuffer {
  return Object.prototype.toString.call(value) === "[object ArrayBuffer]"
}

export class FetchServer {
  private readonly deps: FetchServerDeps
  private readonly live = new Set<Exchange>()

  constructor(deps: FetchServerDeps) {
    this.deps = deps
  }

  /** Exchanges still in progress. */
  get pending(): number {
    return this.live.size
  }

  /**
   * Ends every exchange: those without a response yet get 502, those whose
   * body is flowing are cut off (on tunnel loss and when the page goes away).
   */
  abortAll(): void {
    for (const exchange of [...this.live]) exchange.abort()
  }

  handle(message: SwFetchMessage, port: PortLike): void {
    const send = (m: ExchangeFromPage, transfer: Transferable[] = []) => {
      try {
        port.postMessage(m, transfer)
      } catch {
        // The worker dropped the exchange.
      }
    }
    // Only requests of this page's own generation: anything else was meant
    // for a Host this page no longer (or not yet) serves.
    if (message.gen !== this.deps.gen()) {
      send({ type: "fail", reason: "switched" })
      return
    }
    const tunnel = this.deps.tunnel()
    if (!tunnel) {
      send({ type: "fail", reason: "tunnel" })
      return
    }

    let state: "head" | "body" | "done" = "head"
    let reader: ReadableStreamDefaultReader<Uint8Array> | null = null
    let reading = false

    // Request body pulled from the worker.
    let requestDone = message.body !== "stream"
    let requestController: BodyController | null = null
    let requestPull: (() => void) | null = null
    const wakeRequestPull = () => {
      const wake = requestPull
      requestPull = null
      wake?.()
    }
    const endRequestBody = (error: boolean) => {
      if (requestDone) return
      requestDone = true
      if (error) requestController?.error(new TypeError("Request body failed"))
      else requestController?.close()
      wakeRequestPull()
    }

    let body: ReadableStream<Uint8Array> | null = null
    if (message.body === "buffer") {
      const bytes = new Uint8Array(message.bytes ?? new ArrayBuffer(0))
      body = new ReadableStream<Uint8Array>({
        start(controller) {
          if (bytes.byteLength > 0) controller.enqueue(bytes)
          controller.close()
        },
      })
    } else if (message.body === "stream") {
      body = new ReadableStream<Uint8Array>({
        start(controller) {
          requestController = controller
        },
        pull() {
          if (requestDone) return
          return new Promise<void>((resolve) => {
            requestPull = resolve
            send({ type: "body-pull" })
          })
        },
        cancel() {
          // The tunnel no longer wants it (the Host answered early).
          requestDone = true
          wakeRequestPull()
        },
      })
    }

    const finish = () => {
      if (state === "done") return
      state = "done"
      this.live.delete(exchange)
      port.onmessage = null
      endRequestBody(true)
    }

    const pump = () => {
      if (state !== "body" || !reader || reading) return
      reading = true
      reader.read().then(
        (result) => {
          reading = false
          if (state !== "body") return
          if (result.done) {
            send({ type: "end" })
            finish()
            return
          }
          this.deps.onBytes?.(result.value.byteLength)
          const data = ownedBuffer(result.value)
          send({ type: "chunk", data }, [data])
        },
        () => {
          reading = false
          if (state !== "body") return
          send({ type: "error" })
          finish()
        }
      )
    }

    // Withdraws the request while it waits for a stream slot or its head.
    const opening = new AbortController()
    const exchange: Exchange = {
      abort: () => {
        if (state === "head") {
          opening.abort()
          send({ type: "fail", reason: "tunnel" })
        } else if (state === "body") send({ type: "error" })
        reader?.cancel().catch(() => {})
        finish()
      },
    }
    this.live.add(exchange)

    port.onmessage = (event: MessageEvent) => {
      const m: unknown = event.data
      if (!isObjectWithType(m) || state === "done") return
      switch (m.type) {
        case "body-chunk":
          if (requestDone || !requestController) return
          if (!isArrayBuffer(m.data)) {
            endRequestBody(true)
            return
          }
          requestController.enqueue(new Uint8Array(m.data))
          wakeRequestPull()
          return
        case "body-end":
          endRequestBody(false)
          return
        case "body-error":
          endRequestBody(true)
          return
        case "pull":
          pump()
          return
        case "cancel":
          // The browser dropped the response, or the worker gave up.
          if (state === "head") opening.abort()
          reader?.cancel().catch(() => {})
          finish()
          return
        default:
          return
      }
    }

    const request: TunnelRequest = {
      method: message.method,
      path: message.path,
      query: message.query,
      headers: message.headers,
      body,
      signal: opening.signal,
    }
    tunnel.fetch(request).then(
      (response) => {
        if (state !== "head") {
          response.body?.cancel().catch(() => {})
          return
        }
        if (!response.body) {
          send({
            type: "head",
            status: response.status,
            headers: response.headers,
            body: false,
          })
          finish()
          return
        }
        reader = response.body.getReader()
        state = "body"
        send({
          type: "head",
          status: response.status,
          headers: response.headers,
          body: true,
        })
      },
      () => {
        if (state !== "head") return
        send({ type: "fail", reason: "tunnel" })
        finish()
      }
    )
  }
}
