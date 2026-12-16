/**
 * Which requests the Shell's service worker answers itself, which it sends
 * through the tunnel to the Host, and which it leaves to the network.
 * Pure, so the rules are tested without a worker.
 */

/** The Shell document every Shell navigation is answered with. */
export const SHELL_DOCUMENT = "/"

/** Everything the Shell needs to start, precached at install. */
export const SHELL_ASSETS: readonly string[] = [
  SHELL_DOCUMENT,
  "/__relay/shell.js",
  "/__relay/shell.css",
  "/__relay/icon.svg",
]

const RELAY_PREFIX = "/__relay/"

export type Route =
  /** Not intercepted: the browser fetches it as usual. */
  | { kind: "network" }
  /** A Shell asset, served from the Shell cache (refreshed from the relay). */
  | { kind: "shell"; asset: string }
  /** An App request: through the owner Shell and its tunnel to the Host. */
  | { kind: "forward" }

const NETWORK: Route = { kind: "network" }
const FORWARD: Route = { kind: "forward" }

/** The parts of a `Request` the decision depends on. */
export interface RequestFacts {
  url: string
  method: string
  mode: string
  destination: string
  referrer: string
}

/** Paths of the relay's own HTTP surface (protocol §2). */
function isRelayServicePath(path: string): boolean {
  return (
    path === "/v1" ||
    path.startsWith("/v1/") ||
    path === "/healthz" ||
    path === "/metrics"
  )
}

/**
 * Whether a top-level document navigation should load the Shell rather than
 * an App page. The Shell's own documents send no referrer (its pages carry
 * `Referrer-Policy: no-referrer`), and neither do typed addresses, bookmarks
 * or scanned links; a same-origin referrer therefore means the App, running
 * in the frame, opened this page in a tab of its own (a download, say), and
 * that belongs to the Host. `/` is always the Shell: it is the pairing
 * link's address and the one users come back to.
 */
function isShellNavigation(
  path: string,
  referrer: string,
  origin: string
): boolean {
  if (path === SHELL_DOCUMENT) return true
  if (!referrer) return true
  let ref: URL
  try {
    ref = new URL(referrer)
  } catch {
    return true
  }
  return ref.origin !== origin
}

/**
 * Decides the route of one request. `origin` is the worker's own origin.
 *
 * - Other origins (other relays, external images) are not ours to touch.
 * - `/sw.js` goes to the network, where the relay answers 404, so an App that
 *   tries to register its own worker fails instead of replacing this one.
 * - The relay's API (`/v1…`, `/healthz`, `/metrics`) stays on the relay.
 * - `/__relay/*` is the Shell: known assets from the cache, any other
 *   navigation there (such as the "switched" page) gets the Shell document.
 * - A top-level navigation that is not the App's is the Shell document; the
 *   App's frame itself navigates with destination `iframe`, never `document`.
 * - Everything else is the App's and goes to the Host.
 */
export function classifyRequest(req: RequestFacts, origin: string): Route {
  let url: URL
  try {
    url = new URL(req.url)
  } catch {
    return NETWORK
  }
  if (url.origin !== origin) return NETWORK
  const path = url.pathname
  if (path === "/sw.js" || isRelayServicePath(path)) return NETWORK
  const method = req.method.toUpperCase()
  if (path.startsWith(RELAY_PREFIX)) {
    if (method !== "GET") return NETWORK
    if (SHELL_ASSETS.includes(path)) return { kind: "shell", asset: path }
    if (req.mode === "navigate") {
      return { kind: "shell", asset: SHELL_DOCUMENT }
    }
    return NETWORK
  }
  if (
    req.mode === "navigate" &&
    req.destination === "document" &&
    method === "GET" &&
    isShellNavigation(path, req.referrer, origin)
  ) {
    return { kind: "shell", asset: SHELL_DOCUMENT }
  }
  return FORWARD
}
