// Long HTTP calls carried by the relay Shell.
//
// Inside the Shell every request of the app goes through the Shell's service
// worker, and browsers do not let a service worker hold one fetch for long:
// Chromium stops a worker whose event has not settled after 5 minutes,
// Firefox after the same (its extended idle timeout), and every request the
// worker carries fails with it. Some calls of the app may legitimately run
// for 10 to 30 minutes. A call allowed more than `SHELL_HTTP_MIN_TIMEOUT_MS`
// therefore goes over the app's port to the Shell page, which sends it
// through the tunnel itself and answers with the whole response; nothing
// bounds a page's own requests that way. A Shell that predates this does not
// list the `http` feature in its hello-ack, and such a call then goes through
// the worker as before.
//
// Cancelling (the caller's signal, or the transport's own timeout) tells the
// Shell to drop the request, which resets it in the tunnel so the Host stops
// working on it. So does this document going away (`pagehide`): the Shell
// page outlives the app's frame, and the tunnel sets no deadline of its own,
// so a request nobody waits for any more would otherwise run on in the Host.

import {
  SHELL_FEATURE_HTTP,
  connectRelayShell,
  isRelayEmbedded,
  type RelayShellLink,
} from "./embedded"

/**
 * Calls allowed longer than this go over the port. Well under the ~5 minutes
 * a browser gives a service worker event, and above the transport's default
 * (60 s), so ordinary calls keep using the worker.
 */
export const SHELL_HTTP_MIN_TIMEOUT_MS = 120_000

export interface ShellHttpRequest {
  method: string
  /** Starts with `/`; may carry a `?query`. */
  path: string
  headers: [string, string][]
  body: string | null
  signal?: AbortSignal
}

/**
 * Whether a call allowed `timeoutMs` should go over the port. Synchronous,
 * so ordinary calls reach `fetch` without waiting for anything.
 */
export function wantsShellHttp(timeoutMs: number): boolean {
  return timeoutMs > SHELL_HTTP_MIN_TIMEOUT_MS && isRelayEmbedded()
}

/**
 * The port to send a long call over, or null when the Shell cannot carry it
 * (it predates the `http` feature, or did not answer the hello): the call
 * then goes through the worker.
 */
export async function shellHttpLink(): Promise<RelayShellLink | null> {
  try {
    const link = await connectRelayShell()
    return link.supports(SHELL_FEATURE_HTTP) ? link : null
  } catch {
    return null
  }
}

function abortError(): DOMException {
  return new DOMException("The operation was aborted.", "AbortError")
}

// What `fetch` throws when the network fails, so callers see the same thing
// through either path.
function networkError(): TypeError {
  return new TypeError("Failed to fetch")
}

function isNullBodyStatus(status: number): boolean {
  return status === 204 || status === 205 || status === 304
}

function buildHeaders(pairs: [string, string][]): Headers {
  const headers = new Headers()
  for (const [name, value] of pairs) {
    try {
      headers.append(name, value)
    } catch {
      // A header the Fetch API refuses is one no caller here reads.
    }
  }
  return headers
}

function splitPath(path: string): { path: string; query: string } {
  const at = path.indexOf("?")
  return at < 0
    ? { path, query: "" }
    : { path: path.slice(0, at), query: path.slice(at + 1) }
}

function encodeBody(body: string | null): ArrayBuffer | null {
  if (body === null) return null
  const bytes = new TextEncoder().encode(body)
  // Its own buffer, exactly as long as the text.
  const out = new ArrayBuffer(bytes.byteLength)
  new Uint8Array(out).set(bytes)
  return out
}

let nextRequestId = 0

/** Requests in flight: id → drop it (tell the Shell, fail the caller). */
const inFlight = new Map<string, () => void>()
let pagehideInstalled = false

/**
 * Drops every request in flight: a document going away (or frozen in the
 * back/forward cache) waits for none of them, and each is cancelled in the
 * Shell so its tunnel stream is reset. Best effort: the port may already be
 * closed.
 */
export function abandonShellHttp(): void {
  for (const abandon of [...inFlight.values()]) abandon()
}

function installPagehide(): void {
  if (pagehideInstalled || typeof window === "undefined") return
  pagehideInstalled = true
  window.addEventListener("pagehide", abandonShellHttp)
}

/**
 * Sends a request through the Shell and resolves with the Host's response,
 * whatever its status, like `fetch`. Rejects with an `AbortError`
 * `DOMException` when `signal` aborts and a `TypeError` when the tunnel
 * fails. A body over the relay's limit gets the same 413 the worker gives.
 */
export function shellHttp(
  link: RelayShellLink,
  request: ShellHttpRequest
): Promise<Response> {
  const { signal } = request
  if (signal?.aborted) return Promise.reject(abortError())
  return new Promise<Response>((resolve, reject) => {
    const id = `http-${++nextRequestId}`
    let settled = false
    const settle = (action: () => void) => {
      if (settled) return
      settled = true
      inFlight.delete(id)
      unlisten()
      signal?.removeEventListener("abort", onAbort)
      action()
    }
    const cancel = (error: Error) => {
      if (settled) return
      try {
        link.post({ type: "http-cancel", id })
      } catch {
        // The Shell is gone; nothing left to cancel.
      }
      settle(() => reject(error))
    }
    const onAbort = () => cancel(abortError())
    const unlisten = link.listen(id, (message) => {
      switch (message.type) {
        case "http-done":
          settle(() => {
            try {
              const body = isNullBodyStatus(message.status)
                ? null
                : message.body
              resolve(
                new Response(body, {
                  status: message.status,
                  headers: buildHeaders(message.headers),
                })
              )
            } catch {
              // A status a Response cannot carry.
              reject(networkError())
            }
          })
          return
        case "http-error":
          settle(() => {
            if (message.code === "too_large") {
              resolve(
                new Response("413 too-large\n", {
                  status: 413,
                  headers: {
                    "content-type": "text/plain; charset=utf-8",
                    "x-codeg-relay": "too-large",
                  },
                })
              )
            } else {
              reject(networkError())
            }
          })
          return
        default:
          return
      }
    })
    signal?.addEventListener("abort", onAbort, { once: true })
    installPagehide()
    // Fails like a fetch the browser dropped with its document.
    inFlight.set(id, () => cancel(networkError()))
    const target = splitPath(request.path)
    try {
      link.post({
        type: "http",
        id,
        method: request.method,
        path: target.path,
        query: target.query,
        headers: request.headers,
        body: encodeBody(request.body),
      })
    } catch {
      settle(() => reject(networkError()))
    }
  })
}
