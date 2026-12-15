// Shared helpers for web-mode HTTP calls — the JSON transport in
// `web-transport.ts` and direct multipart/file callers in `lib/api.ts` both
// need consistent token retrieval and 401 redirect behavior. Keeping them in
// one place means a future move from `localStorage` to cookies (or rotation
// rules, multi-tenant prefixing, etc.) doesn't have to be remembered at every
// call site.

import { keepHarnessLinkForLogin } from "@/lib/harness-link"
import { isRelayEmbedded } from "@/lib/relay/embedded"
import { keepSrnResultForLogin } from "@/lib/srn-account/web-result"

const TOKEN_KEY = "codeg_token"
// Set when the server admitted this browser without a token: a proxy in front
// of it vouched for the user (`CODEG_AUTH=proxy-jwt` on codeg-server).
const PROXY_AUTH_KEY = "codeg_proxy_auth"
// As long as the transport's own health probe waits (`web-transport.ts`).
const PROBE_TIMEOUT_MS = 8_000

// Codeg marks its own 401 with this bearer challenge (`web/auth.rs`). A 401
// without it came from something in front of Codeg — typically an
// identity-aware proxy whose session expired — and re-entering the Codeg token
// cannot fix that; a top-level reload lets the proxy run its login flow.
const CODEG_CHALLENGE = /^bearer\s+realm="codeg"(?:\s*,|$)/i

export type UnauthorizedSource = "codeg" | "proxy"

export function codegAuthHeaders(token: string): Record<string, string> {
  return {
    // Signed in through a proxy there is no token, and an empty bearer is
    // noise at best.
    ...(token ? { Authorization: `Bearer ${token}` } : {}),
    // Asks a proxy in front of Codeg (e.g. Cloudflare Access) to answer an
    // expired session with 401 instead of a redirect to its login page on
    // another origin, which fetch cannot follow and reports as a network
    // error — leaving the UI reconnecting forever.
    "X-Requested-With": "XMLHttpRequest",
  }
}

/**
 * Who answered a 401, from its `WWW-Authenticate` header (null if absent).
 * Signed in through a proxy without a token, every 401 is the proxy's to
 * resolve: there is no token to re-enter, only the proxy's login.
 */
export function unauthorizedSource(
  challenge: string | null
): UnauthorizedSource {
  // Inside the relay Shell the Host's bridge authenticates every request;
  // a 401 there is not something a token typed in here could fix.
  if (isRelayEmbedded()) return "proxy"
  if (isProxyAuthenticated() && !getCodegToken()) return "proxy"
  return CODEG_CHALLENGE.test((challenge ?? "").trim()) ? "codeg" : "proxy"
}

/**
 * Admitted without a token: by a proxy in front of Codeg, or — inside the
 * relay Shell — by the Host's relay bridge, which drops whatever
 * authorization the request carries and puts in its own.
 */
export function isProxyAuthenticated(): boolean {
  if (isRelayEmbedded()) return true
  return localStorage.getItem(PROXY_AUTH_KEY) === "1"
}

/** A token, or a proxy that admitted this browser without one. */
export function hasCodegCredentials(): boolean {
  return Boolean(getCodegToken()) || isProxyAuthenticated()
}

/**
 * Asks the server whether it admits this browser without a token, which it
 * does only when a proxy in front of it vouched for the user. Remembers the
 * answer for the transport; an unreachable server leaves it as it was.
 */
export async function probeProxyAuthentication(): Promise<
  "proxy" | "unauthorized" | "unreachable"
> {
  // The relay bridge vouches for every request from the Shell: there is
  // nothing to ask, and no login page to send this browser to.
  if (isRelayEmbedded()) return "proxy"
  // A server that takes the request and never answers counts as unreachable,
  // rather than holding the page, or a subscription waiting on this, forever.
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), PROBE_TIMEOUT_MS)
  let res: Response
  try {
    res = await fetch("/api/health", {
      method: "POST",
      headers: { "Content-Type": "application/json", ...codegAuthHeaders("") },
      body: "{}",
      signal: controller.signal,
    })
  } catch {
    return "unreachable"
  } finally {
    clearTimeout(timeout)
  }
  if (res.ok) {
    localStorage.setItem(PROXY_AUTH_KEY, "1")
    return "proxy"
  }
  if (res.status === 401) {
    localStorage.removeItem(PROXY_AUTH_KEY)
    return "unauthorized"
  }
  return "unreachable"
}

export function getCodegToken(): string {
  // The relay bridge would strip it anyway; sent through the Shell it would
  // only travel further than it needs to.
  if (isRelayEmbedded()) return ""
  return localStorage.getItem(TOKEN_KEY) ?? ""
}

export function redirectToCodegLogin(): void {
  // Inside the relay Shell there is no token to enter: the Shell holds this
  // device's credential. Loading the app again asks the Host afresh.
  if (isRelayEmbedded()) {
    window.location.reload()
    return
  }
  if (window.location.pathname.startsWith("/login")) return
  // The login page is reached without the query, so a Harness item this page
  // was opened for — and has not been able to show — is kept for after it,
  // and so is how an SRN sign-in it came back from ended.
  keepHarnessLinkForLogin()
  keepSrnResultForLogin()
  localStorage.removeItem(TOKEN_KEY)
  localStorage.removeItem(PROXY_AUTH_KEY)
  // A full page load is intended: it drops every in-memory session and
  // connection the rejected token was holding.
  // eslint-disable-next-line @next/next/no-location-assign-relative-destination -- full reload is intended
  window.location.href = "/login"
}
