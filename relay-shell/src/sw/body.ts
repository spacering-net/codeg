/**
 * Request and response body rules of the forwarding path (pure helpers).
 */

export type BodyPlan =
  | { kind: "none" }
  /** Read `request.body` piece by piece as the tunnel asks for it. */
  | { kind: "stream" }
  /** No body stream in this browser: `arrayBuffer()`, then check the size. */
  | { kind: "buffer" }
  /** Refused up front from its declared length. */
  | { kind: "too_large" }

export function planRequestBody(input: {
  method: string
  contentLength: string | null
  hasStream: boolean
  limit: number
}): BodyPlan {
  const method = input.method.toUpperCase()
  if (method === "GET" || method === "HEAD") return { kind: "none" }
  const declared = parseContentLength(input.contentLength)
  if (declared !== null && declared > input.limit) return { kind: "too_large" }
  return input.hasStream ? { kind: "stream" } : { kind: "buffer" }
}

function parseContentLength(value: string | null): number | null {
  if (value === null) return null
  const text = value.trim()
  if (!/^\d+$/.test(text)) return null
  return Number(text)
}

/** Bytes counted so far exceed the limit. */
export function exceedsLimit(total: number, limit: number): boolean {
  return total > limit
}

/** Statuses a `Response` must be built without a body for. */
export function isNullBodyStatus(status: number): boolean {
  return status === 204 || status === 205 || status === 304
}

/** The browser gets no body for these, whatever the Host sent. */
export function responseHasNoBody(method: string, status: number): boolean {
  return method.toUpperCase() === "HEAD" || isNullBodyStatus(status)
}

/**
 * RESP_OPEN carries 200..599 (the Host bridge never sends 1xx); anything
 * else is a protocol error the browser sees as 502. `Response` itself throws
 * outside 200..599.
 */
export function isForwardableStatus(status: unknown): status is number {
  return (
    typeof status === "number" &&
    Number.isInteger(status) &&
    status >= 200 &&
    status <= 599
  )
}

export function headerPairs(headers: Headers): [string, string][] {
  const out: [string, string][] = []
  headers.forEach((value, name) => {
    out.push([name, value])
  })
  return out
}

/**
 * `Headers` from name/value pairs, skipping any the Fetch API refuses: the
 * Host bridge already filtered them, and one bad header must not cost the
 * whole response.
 */
export function buildHeaders(pairs: readonly [string, string][]): Headers {
  const headers = new Headers()
  for (const [name, value] of pairs) {
    try {
      headers.append(name, value)
    } catch {
      // Invalid name or value: dropped.
    }
  }
  return headers
}

/** Replaces (or adds) one header in a pair list. */
export function setHeaderPair(
  pairs: [string, string][],
  name: string,
  value: string
): [string, string][] {
  const lower = name.toLowerCase()
  const out = pairs.filter(([n]) => n.toLowerCase() !== lower)
  out.push([lower, value])
  return out
}
