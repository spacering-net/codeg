// Shared helpers for web-mode HTTP calls — the JSON transport in
// `web-transport.ts` and direct multipart/file callers in `lib/api.ts` both
// need consistent token retrieval and 401 redirect behavior. Keeping them in
// one place means a future move from `localStorage` to cookies (or rotation
// rules, multi-tenant prefixing, etc.) doesn't have to be remembered at every
// call site.

import { keepHarnessLinkForLogin } from "@/lib/harness-link"
import { isRelayEmbedded } from "@/lib/relay/embedded"
import { isNativeShell } from "@/lib/transport/detect"
import { keepSrnResultForLogin } from "@/lib/srn-account/web-result"

// The browser's credential: its own device token (`cdt_…`, see
// `web/direct_devices.rs`) or, until it is exchanged, the shared access token.
const TOKEN_KEY = "codeg_token"
// Set when the server admitted this browser without a token: a proxy in front
// of it vouched for the user (`CODEG_AUTH=proxy-jwt` on codeg-server).
const PROXY_AUTH_KEY = "codeg_proxy_auth"
// As long as the transport's own health probe waits (`web-transport.ts`).
const PROBE_TIMEOUT_MS = 8_000

const DEVICE_TOKEN_PREFIX = "cdt_"
// One exchange at a time across this origin's tabs: the Web Locks name, or,
// where Web Locks are missing, a localStorage marker `<ms>:<random>` that
// counts as held for a while after it was written.
const EXCHANGE_LOCK_NAME = "codeg-device-token-exchange"
const EXCHANGE_MARKER_KEY = "codeg_token_exchange"
const EXCHANGE_MARKER_TTL_MS = 15_000
const EXCHANGE_MARKER_POLL_MS = 100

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
  // In the mobile app the challenge says it: Codeg's own means the computer
  // no longer takes this phone, any other is a proxy's in front of it.
  if (!isNativeShell() && isProxyAuthenticated() && !getCodegToken()) {
    return "proxy"
  }
  return CODEG_CHALLENGE.test((challenge ?? "").trim()) ? "codeg" : "proxy"
}

/**
 * Admitted without a token: by a proxy in front of Codeg, or — inside the
 * relay Shell or the mobile app — by what carries the page's requests, which
 * drops whatever authorization they have and puts in the device's own.
 */
export function isProxyAuthenticated(): boolean {
  if (isRelayEmbedded() || isNativeShell()) return true
  return localStorage.getItem(PROXY_AUTH_KEY) === "1"
}

/** A token, or a proxy that admitted this browser without one. */
export function hasCodegCredentials(): boolean {
  return Boolean(getCodegToken()) || isProxyAuthenticated()
}

/**
 * What the server's health check answers `token` (empty: none), or `null`
 * when it cannot be reached. A server that takes the request and never
 * answers counts as unreachable, rather than holding the page, or a
 * subscription waiting on this, forever.
 */
async function askHealth(token: string): Promise<Response | null> {
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), PROBE_TIMEOUT_MS)
  try {
    return await fetch("/api/health", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...codegAuthHeaders(token),
      },
      body: "{}",
      signal: controller.signal,
    })
  } catch {
    return null
  } finally {
    clearTimeout(timeout)
  }
}

/**
 * Whether this browser holds a token the server still takes, so there is
 * nothing to sign in for.
 */
export async function isStoredTokenAccepted(): Promise<boolean> {
  const token = getCodegToken()
  return token !== "" && (await askHealth(token))?.ok === true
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
  const res = await askHealth("")
  if (!res) return "unreachable"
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

// ── Device token ─────────────────────────────────────────────────────────
//
// Every browser that reaches Codeg directly gets a token of its own, so it
// can be removed alone. The shared access token only adds browsers: once this
// browser holds it (the login form), it registers itself and keeps the device
// token instead. A browser that stored the shared token before device tokens
// existed exchanges it the same way, before its first WebSocket, without
// noticing. A failed exchange keeps the shared token, which still works, and
// is tried again on the next page load.

/** Whether `token` is a device token rather than the shared access token. */
export function isDeviceToken(token: string): boolean {
  return (
    token.length > DEVICE_TOKEN_PREFIX.length &&
    token.startsWith(DEVICE_TOKEN_PREFIX)
  )
}

function detectPlatform(ua: string): string {
  if (/iPhone/.test(ua)) return "iPhone"
  if (/iPad/.test(ua)) return "iPad"
  if (/Android/.test(ua)) return "Android"
  if (/CrOS/.test(ua)) return "ChromeOS"
  if (/Macintosh|Mac OS X/.test(ua)) return "Mac"
  if (/Windows/.test(ua)) return "Windows"
  if (/Linux/.test(ua)) return "Linux"
  return ""
}

function detectBrowser(ua: string): string {
  // Order matters: Edge and Opera carry "Chrome", Chrome carries "Safari",
  // and iOS browsers use their own tokens on top of WebKit.
  if (/EdgiOS|EdgA|Edg\//.test(ua)) return "Edge"
  if (/OPR\/|Opera/.test(ua)) return "Opera"
  if (/FxiOS|Firefox\//.test(ua)) return "Firefox"
  if (/CriOS|Chrome\//.test(ua)) return "Chrome"
  if (/Safari\//.test(ua)) return "Safari"
  return ""
}

/**
 * The name a browser registers under, as relay devices are named:
 * `"Chrome on Mac"`, `"Safari on iPhone"`, … or `"Browser"`.
 */
export function deviceNameFromUserAgent(ua: string): string {
  const browser = detectBrowser(ua)
  const platform = detectPlatform(ua)
  if (browser && platform) return `${browser} on ${platform}`
  return browser || platform || "Browser"
}

function storedToken(): string {
  return localStorage.getItem(TOKEN_KEY) ?? ""
}

// The exchange in flight, and the shared tokens already tried on this page
// load (a failure waits for the next load rather than repeating).
let exchange: Promise<void> | null = null
const attempted = new Set<string>()
// The server refused this page load's registration: its device list is full.
let refusedFull = false

/**
 * Whether this page load's registration was refused because the list of
 * direct-access devices is full: the browser goes on with the shared token
 * until some are removed and the page is loaded again.
 */
export function deviceRegistrationRefusedFull(): boolean {
  return refusedFull
}

function needsExchange(): boolean {
  if (typeof window === "undefined" || isRelayEmbedded()) return false
  const token = storedToken()
  return token !== "" && !isDeviceToken(token) && !attempted.has(token)
}

/**
 * Exchanges a stored shared access token for this browser's device token.
 * Resolves when done, whatever the outcome; never rejects. Nothing to do for
 * a device token, no token, or inside the relay Shell.
 */
export function ensureDeviceToken(): Promise<void> {
  if (!needsExchange()) return exchange ?? Promise.resolve()
  const shared = storedToken()
  attempted.add(shared)
  const run: Promise<void> = runExclusive(() => exchangeSharedToken(shared))
    .catch(() => {
      // Kept the shared token; the next page load tries again.
    })
    .finally(() => {
      if (exchange === run) exchange = null
    })
  exchange = run
  return run
}

/**
 * The exchange a WebSocket has to wait for, or `null` when there is none
 * and it may open at once. The server ties a socket to the device that
 * opened it, so none opens with the shared token while it can still be
 * exchanged.
 */
export function pendingDeviceTokenExchange(): Promise<void> | null {
  if (needsExchange()) return ensureDeviceToken()
  return exchange
}

/**
 * Signs this browser in with the shared access token (the login form):
 * stores it and exchanges it for a device token right away. A browser whose
 * device token still works keeps it: exchanging again would only add a second
 * device for the same browser.
 */
export async function signInWithAccessToken(token: string): Promise<void> {
  if (isDeviceToken(getCodegToken()) && (await isStoredTokenAccepted())) return
  localStorage.setItem(TOKEN_KEY, token)
  await ensureDeviceToken()
}

async function exchangeSharedToken(shared: string): Promise<void> {
  // Another tab finished first (it stored the device token), or the user
  // signed in afresh meanwhile: nothing left to exchange.
  if (storedToken() !== shared) return
  const token = await registerDevice(shared)
  if (token && storedToken() === shared) {
    localStorage.setItem(TOKEN_KEY, token)
  }
}

/** The device token the server hands out, or `null` on any failure. */
async function registerDevice(shared: string): Promise<string | null> {
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), PROBE_TIMEOUT_MS)
  try {
    const res = await fetch("/api/direct_devices_register", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...codegAuthHeaders(shared),
      },
      body: JSON.stringify({
        name: deviceNameFromUserAgent(
          typeof navigator === "undefined" ? "" : navigator.userAgent
        ),
      }),
      signal: controller.signal,
    })
    // 5xx and network errors are passing; a 401 is the transport's to
    // report, and a full device list (409) the settings page's. Either way
    // the shared token keeps working.
    if (res.status === 409) refusedFull = true
    if (!res.ok) return null
    const body: unknown = await res.json()
    const token =
      body && typeof body === "object" && "token" in body
        ? (body as { token: unknown }).token
        : null
    return typeof token === "string" && isDeviceToken(token) ? token : null
  } catch {
    return null
  } finally {
    clearTimeout(timeout)
  }
}

function runExclusive(task: () => Promise<void>): Promise<void> {
  const locks =
    typeof navigator !== "undefined" && "locks" in navigator
      ? navigator.locks
      : undefined
  if (!locks) return withExchangeMarker(task)
  const granted: Promise<unknown> = locks.request(EXCHANGE_LOCK_NAME, task)
  return granted.then(() => undefined)
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function markerIsFresh(marker: string): boolean {
  const writtenAt = Number(marker.split(":")[0])
  // A marker dated far ahead (the clock was set back) is not waited on
  // forever either.
  return (
    Number.isFinite(writtenAt) &&
    Math.abs(Date.now() - writtenAt) < EXCHANGE_MARKER_TTL_MS
  )
}

// Without Web Locks: localStorage has no compare-and-set, so a tab writes its
// marker, waits a moment and checks it is still its own; of two tabs writing
// at once, the later write wins and the other waits. A marker left by a tab
// that closed mid-exchange stops counting after a while; a fresh one is
// always waited on, however long this tab has waited already, or two tabs
// would both register.
async function withExchangeMarker(task: () => Promise<void>): Promise<void> {
  const tab = Math.random().toString(36).slice(2)
  let mine = ""
  for (;;) {
    const held = localStorage.getItem(EXCHANGE_MARKER_KEY)
    if (!held || !markerIsFresh(held)) {
      mine = `${Date.now()}:${tab}`
      localStorage.setItem(EXCHANGE_MARKER_KEY, mine)
      await sleep(EXCHANGE_MARKER_POLL_MS)
      if (localStorage.getItem(EXCHANGE_MARKER_KEY) === mine) break
    } else {
      await sleep(EXCHANGE_MARKER_POLL_MS)
    }
  }
  try {
    await task()
  } finally {
    if (localStorage.getItem(EXCHANGE_MARKER_KEY) === mine) {
      localStorage.removeItem(EXCHANGE_MARKER_KEY)
    }
  }
}

/** Test-only: forget this page load's exchange state, as a reload would. */
export function __resetDeviceTokenExchangeForTests(): void {
  exchange = null
  attempted.clear()
  refusedFull = false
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
