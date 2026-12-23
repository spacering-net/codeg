// SSR-safe adapter between the `WebTransport` connection-health state machine
// and React's `useSyncExternalStore`. Kept as plain functions (no context,
// no hooks) so the single global `<WebConnectionGuard>` can subscribe without
// threading the transport singleton through the tree.
//
// Every accessor is guarded three ways:
//   1. SSR / static-export prerender (`window` undefined) → stable "connected"
//      so the dialog never renders server-side and hydration stays clean.
//   2. Non-web runtime (Tauri desktop) → no-op; desktop has no browser WS.
//   3. Remote-desktop windows → no-op; those use their own full-screen
//      "connection expired" gate (see remote-connection-context.tsx) and must
//      not stack a second dialog.

import { detectEnvironment } from "./detect"
import { getShellTransport, isRemoteDesktopMode } from "./index"
import type { UnauthorizedSource } from "./web-auth"
import {
  INITIAL_WEB_LINK,
  type WebConnState,
  type WebLink,
  type WebTransport,
} from "./web-transport"

// Module-level constant so `getServerSnapshot` returns a STABLE reference on
// every call — React warns / loops if the server snapshot identity changes.
const CONNECTED: WebConnState = "connected"

const noop = () => {}

// Resolve the active WebTransport, or null when the reconnect dialog must stay
// dormant (SSR, desktop, remote-desktop). The shape check is belt-and-braces:
// the env guard already guarantees a WebTransport, but it keeps a future
// transport swap from crashing the dialog plumbing.
function webTransport(): WebTransport | null {
  if (typeof window === "undefined") return null
  if (detectEnvironment() !== "web" || isRemoteDesktopMode()) return null
  const transport = getShellTransport()
  if (
    typeof (transport as Partial<WebTransport>).subscribeConnection !==
    "function"
  ) {
    return null
  }
  return transport as WebTransport
}

/** Whether this page was served by the server it talks to — false on desktop
 *  and in remote-desktop windows, whose pages ship with the app. */
export function usesWebTransport(): boolean {
  return webTransport() !== null
}

export function subscribeWebConnection(callback: () => void): () => void {
  const transport = webTransport()
  if (!transport) return noop
  return transport.subscribeConnection(callback)
}

export function getWebConnectionSnapshot(): WebConnState {
  return webTransport()?.getConnectionSnapshot() ?? CONNECTED
}

export function getWebConnectionServerSnapshot(): WebConnState {
  return CONNECTED
}

/** The link with what there is to say about it (`WebLink`). */
export function getWebLinkSnapshot(): WebLink {
  return webTransport()?.getLinkSnapshot() ?? INITIAL_WEB_LINK
}

export function getWebLinkServerSnapshot(): WebLink {
  return INITIAL_WEB_LINK
}

/** The person's "Try again": an attempt right now, from scratch. */
export function retryWebLink(): void {
  webTransport()?.retryNow()
}

/** The link may have gone, or may be back (`WebTransport.nudge`). */
export function nudgeWebLink(): void {
  webTransport()?.nudge()
}

/**
 * Funnel a definitive HTTP 401 (e.g. from a raw file-upload fetch in
 * `lib/api.ts` that bypasses `WebTransport.call`) into the same unauthorized
 * dialog state, rather than an abrupt redirect. No-op off the web shell.
 */
export function notifyWebUnauthorized(source: UnauthorizedSource): void {
  webTransport()?.markUnauthorized(source)
}
