// What this page asks of the Codeg mobile app when it runs inside it
// (`isNativeShell`). The app answers its own paths on the page's origin
// (`/__codeg_native/…`, `codeg-mobile-core`'s `proxy/native.rs`); there is
// no IPC. The app lists what it can do (`features`), and each capability is
// used only when listed: an older app, or one on a phone without the piece,
// leaves the page doing what it does in a browser.

import { useEffect, useState } from "react"

import type { PushStatus } from "@/lib/relay/push-api"
import { isNativeShell } from "@/lib/transport/detect"

const NATIVE_PATH = "/__codeg_native/v1"

/** The capabilities an app may list. */
export type NativeFeature =
  | "switcher"
  | "events"
  | "open-external"
  | "share-file"
  | "save-file"
  | "haptics"
  | "theme"
  | "insets"
  | "push"
  | "reconnect"
  | "microphone"
  | "keep-awake"

export interface NativeShellInfo {
  contract: number
  app: { version: string; platform: string }
  host: { id: string; name: string }
  route?: "direct" | "relay"
  features: string[]
}

let infoRequest: Promise<NativeShellInfo | null> | null = null
let knownInfo: NativeShellInfo | null = null

async function fetchNativeShellInfo(): Promise<NativeShellInfo | null> {
  try {
    const res = await fetch(`${NATIVE_PATH}/info`, {
      credentials: "same-origin",
    })
    return res.ok ? ((await res.json()) as NativeShellInfo) : null
  } catch {
    return null
  }
}

/**
 * The app's description of this page's computer, asked once per page (again
 * after a failed ask); null outside the app.
 */
export function loadNativeShellInfo(): Promise<NativeShellInfo | null> {
  if (!isNativeShell()) return Promise.resolve(null)
  if (!infoRequest) {
    const request = fetchNativeShellInfo().then((info) => {
      knownInfo = info
      if (!info && infoRequest === request) infoRequest = null
      return info
    })
    infoRequest = request
  }
  return infoRequest
}

/**
 * Whether the app offers `feature`, as far as known right now: false until
 * the app has answered (`loadNativeShellInfo`). For decisions that cannot
 * wait, such as inside a click.
 */
export function nativeFeatureNow(feature: NativeFeature): boolean {
  return isNativeShell() && (knownInfo?.features.includes(feature) ?? false)
}

/** Whether the app offers `feature` (asking it first if need be). */
export async function hasNativeFeature(
  feature: NativeFeature
): Promise<boolean> {
  const info = await loadNativeShellInfo()
  return info?.features.includes(feature) ?? false
}

/** Forgets what the app said: for tests. */
export function resetNativeShellForTests(): void {
  infoRequest = null
  knownInfo = null
  keepAwakeCalls = Promise.resolve()
  eventSource?.close()
  eventSource = null
  eventHandlers.clear()
  openHandlers.clear()
  pendingOpen = null
}

/**
 * The app's description of this page's computer, once known; null outside
 * the app (or if the app does not answer).
 */
export function useNativeShellInfo(): NativeShellInfo | null {
  const [info, setInfo] = useState<NativeShellInfo | null>(knownInfo)
  useEffect(() => {
    if (!isNativeShell()) return
    let live = true
    void loadNativeShellInfo().then((next) => {
      if (live) setInfo(next)
    })
    return () => {
      live = false
    }
  }, [])
  return info
}

function post(path: string, body: unknown): Promise<Response> {
  return fetch(`${NATIVE_PATH}/${path}`, {
    method: "POST",
    credentials: "same-origin",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  })
}

/**
 * Shows the app's list of computers (leaving this page). `removed`: with
 * word on this one's row that it no longer takes this phone, and the way to
 * add it again (an app too old for that shows the list alone).
 */
export async function openNativeSwitcher(removed = false): Promise<void> {
  const query = removed ? "?reason=revoked" : ""
  await fetch(`${NATIVE_PATH}/switcher${query}`, {
    method: "POST",
    credentials: "same-origin",
  })
}

/**
 * Has the app look for this page's computer again: check the tunnel it holds
 * and make a new one if that is dead, take the relay when the computer no
 * longer answers on this network. Resolves when it is done, or at once where
 * the app offers no such thing. Never rejects: what comes of it shows in the
 * requests after it.
 */
export async function reopenNativeRoute(signal?: AbortSignal): Promise<void> {
  if (!nativeFeatureNow("reconnect")) return
  try {
    await fetch(`${NATIVE_PATH}/reconnect`, {
      method: "POST",
      credentials: "same-origin",
      signal,
    })
  } catch {
    // The requests after it say what is wrong.
  }
}

// ---- Opening outside the app -----------------------------------------------

/** An address to open outside the app: another origin's web page, or mail. */
function externalAddress(url: string): string | null {
  try {
    const parsed = new URL(url, window.location.href)
    if (parsed.protocol === "mailto:") return parsed.href
    const web = parsed.protocol === "http:" || parsed.protocol === "https:"
    return web && parsed.origin !== window.location.origin ? parsed.href : null
  } catch {
    return null
  }
}

/**
 * Opens `url` in the phone's browser (or mail app) when the app offers it,
 * and says whether it did; otherwise the caller opens it its own way. Decided
 * right away, so it can stand in for `window.open` inside a click (the app
 * needs no gesture of the page's).
 */
export function openExternalNatively(url: string): boolean {
  if (!nativeFeatureNow("open-external")) return false
  const address = externalAddress(url)
  if (!address) return false
  void post("open-external", { url: address }).catch((err: unknown) => {
    console.warn("[native] could not open a link outside the app:", err)
  })
  return true
}

// ---- Files -----------------------------------------------------------------

export type NativeFileAction = "share" | "save"

/** What a file offered to the app came to. */
export type NativeFileResult = "done" | "dismissed"

async function handOver(
  action: NativeFileAction,
  blob: Blob,
  name: string
): Promise<NativeFileResult> {
  const query = new URLSearchParams({
    name,
    type: blob.type || "application/octet-stream",
  })
  const res = await fetch(`${NATIVE_PATH}/${action}?${query.toString()}`, {
    method: "POST",
    credentials: "same-origin",
    body: blob,
  })
  if (!res.ok) {
    let reason = `${res.status}`
    try {
      const body = (await res.json()) as { error?: string }
      if (body.error) reason = body.error
    } catch {
      // Not JSON: the status says enough.
    }
    throw new Error(`The app could not take the file (${reason})`)
  }
  const body = (await res.json()) as { done?: boolean }
  return body.done === true ? "done" : "dismissed"
}

/**
 * Saves a file through the app: on iOS its share sheet (which has "Save to
 * Files" and "Save Image", and is how iOS saves), elsewhere its save dialog
 * when it has one. `null` when the app can do neither: the caller falls
 * back to what it does in a browser. Throws when the app could not take it.
 */
export async function saveFileNatively(
  blob: Blob,
  name: string
): Promise<NativeFileResult | null> {
  const info = await loadNativeShellInfo()
  if (!info) return null
  const share = info.features.includes("share-file")
  const save = info.features.includes("save-file")
  const preferShare = info.app.platform === "ios"
  if (share && (preferShare || !save)) return handOver("share", blob, name)
  if (save) return handOver("save", blob, name)
  return null
}

/** Offers a file to the app's share sheet; `null` when it has none. */
export async function shareFileNatively(
  blob: Blob,
  name: string
): Promise<NativeFileResult | null> {
  if (!(await hasNativeFeature("share-file"))) return null
  return handOver("share", blob, name)
}

/** The file name a download link asks for, or one from its address. */
function downloadName(anchor: HTMLAnchorElement, url: URL): string {
  const asked = anchor.getAttribute("download")?.trim()
  if (asked) return asked
  if (url.protocol === "http:" || url.protocol === "https:") {
    const last = decodeURIComponent(url.pathname.split("/").pop() ?? "")
    if (last) return last
  }
  return "download"
}

/**
 * Makes the page's downloads work inside the app: the WebView does nothing
 * with a click on `a[download]` (blob, data or own-origin addresses alike).
 * Such a click goes to the app instead (`saveFileNatively`). Object URLs are
 * noted as they are made, since the code that makes one usually revokes it
 * right after the click, before it could be read back. Returns the undo.
 */
export function installNativeDownloads(
  onError: (err: unknown) => void
): () => void {
  const blobs = new Map<string, Blob>()
  const createObjectURL = URL.createObjectURL
  const revokeObjectURL = URL.revokeObjectURL
  URL.createObjectURL = function (object: Blob | MediaSource): string {
    const url = createObjectURL.call(URL, object)
    if (object instanceof Blob) blobs.set(url, object)
    return url
  }
  URL.revokeObjectURL = function (url: string): void {
    blobs.delete(url)
    revokeObjectURL.call(URL, url)
  }

  const onClick = (event: MouseEvent) => {
    const anchor = (event.target as Element | null)?.closest?.("a[download]")
    if (!(anchor instanceof HTMLAnchorElement) || !anchor.href) return
    let url: URL
    try {
      url = new URL(anchor.href)
    } catch {
      return
    }
    const local = url.protocol === "blob:" || url.protocol === "data:"
    if (!local && url.origin !== window.location.origin) {
      // Another site's file: a link out of the app.
      return
    }
    event.preventDefault()
    const name = downloadName(anchor, url)
    // Read now: the code that made the object URL may revoke it right after
    // this click. One made before the app's note-taking began is read back
    // while it lasts.
    const kept = url.protocol === "blob:" ? blobs.get(url.href) : undefined
    const blob: Promise<Blob> = kept
      ? Promise.resolve(kept)
      : fetch(url.href, { credentials: "same-origin" }).then((res) => {
          if (!res.ok) throw new Error(`${res.status}`)
          return res.blob()
        })
    void blob.then((file) => saveFileNatively(file, name)).catch(onError)
  }
  // Capture: before the page's own handlers, which may stop it.
  document.addEventListener("click", onClick, true)
  return () => {
    document.removeEventListener("click", onClick, true)
    URL.createObjectURL = createObjectURL
    URL.revokeObjectURL = revokeObjectURL
  }
}

// ---- Voice input -----------------------------------------------------------

let keepAwakeCalls: Promise<void> = Promise.resolve()

/**
 * Keeps the phone's screen on, when the app can (while recording). Calls take
 * effect one after another, so the last one decides. The app lets the screen
 * go by itself when this page is left or the app goes to the background.
 * Never rejects.
 */
export function setKeepAwake(on: boolean): Promise<void> {
  keepAwakeCalls = keepAwakeCalls.then(async () => {
    if (!(await hasNativeFeature("keep-awake"))) return
    try {
      await post("keep-awake", { on })
    } catch {
      // The screen may go off: nothing to report.
    }
  })
  return keepAwakeCalls
}

// ---- Haptics, theme, insets ------------------------------------------------

export type NativeHaptic = "light" | "success" | "warning"

/** A tap of the phone, when the app offers it. */
export function nativeHaptic(kind: NativeHaptic): void {
  if (!nativeFeatureNow("haptics")) return
  void post("haptic", { kind }).catch(() => {
    // A tap that did not happen is nothing to report.
  })
}

/** Tells the app the page's theme, for the system's bars. */
export async function reportNativeTheme(dark: boolean): Promise<void> {
  if (!(await hasNativeFeature("theme"))) return
  await post("theme", { dark })
}

export interface NativeInsets {
  top: number
  right: number
  bottom: number
  left: number
}

/** What the system's bars cover, when the app tells (Android). */
export async function fetchNativeInsets(): Promise<NativeInsets | null> {
  if (!(await hasNativeFeature("insets"))) return null
  try {
    const res = await fetch(`${NATIVE_PATH}/insets`, {
      credentials: "same-origin",
    })
    return res.ok ? ((await res.json()) as NativeInsets) : null
  } catch {
    return null
  }
}

/**
 * Puts the app's insets on the page as `--native-safe-top` (and right,
 * bottom, left), which the phone UI takes where they are larger than
 * `env(safe-area-inset-*)` (`--safe-*` in globals.css).
 */
export function applyNativeInsets(insets: NativeInsets): void {
  const style = document.documentElement.style
  for (const side of ["top", "right", "bottom", "left"] as const) {
    const value = Number.isFinite(insets[side]) ? Math.max(0, insets[side]) : 0
    style.setProperty(`--native-safe-${side}`, `${value}px`)
  }
}

// ---- Push ------------------------------------------------------------------

/**
 * Whether the system lets the app notify: `prompt` until the person was
 * asked, `unsupported` where the phone has no push service the app can use
 * (an Android phone without Google's).
 */
export type NativePushPermission =
  | "granted"
  | "denied"
  | "prompt"
  | "unsupported"

/** The app's push switch for this computer. */
export interface NativePushState {
  permission: NativePushPermission
  /** The person turned push on for this computer (in the app). */
  enabled: boolean
}

/** Why the app could not do what was asked, from its `{error}` answer. */
export class NativePushError extends Error {
  constructor(readonly reason: string) {
    super(`The app could not change push notifications (${reason})`)
    this.name = "NativePushError"
  }
}

async function nativeFailure(res: Response): Promise<NativePushError> {
  let reason = `${res.status}`
  try {
    const body = (await res.json()) as { error?: string }
    if (body.error) reason = body.error
  } catch {
    // Not JSON: the status says enough.
  }
  return new NativePushError(reason)
}

/**
 * The app's push switch and the system's permission for this computer;
 * `null` when the app offers no push (an older app, or outside it).
 */
export async function fetchNativePush(): Promise<NativePushState | null> {
  if (!(await hasNativeFeature("push"))) return null
  const res = await fetch(`${NATIVE_PATH}/push`, {
    credentials: "same-origin",
  })
  if (!res.ok) throw await nativeFailure(res)
  return (await res.json()) as NativePushState
}

/**
 * Turns the app's push for this computer on or off. The app asks the system
 * for permission first if need be, subscribes this phone with the computer
 * (or unsubscribes it), and answers with the computer's push status. The
 * keys stay in the app: the page only flips the switch.
 */
export async function setNativePush(enabled: boolean): Promise<PushStatus> {
  const res = await post("push", { enabled })
  if (!res.ok) throw await nativeFailure(res)
  return (await res.json()) as PushStatus
}

// ---- Events ----------------------------------------------------------------

/** What the app tells the page as it happens (`/__codeg_native/v1/events`). */
export type NativeShellEvent = "resumed" | "tunnel-ready"

const EVENT_NAMES: readonly NativeShellEvent[] = ["resumed", "tunnel-ready"]

let eventSource: EventSource | null = null
const eventHandlers = new Set<(event: NativeShellEvent) => void>()
const openHandlers = new Set<(conversationId: number) => void>()
/** A tapped notification's conversation that came before anything listened
 *  for it (the stream opened for another subscriber first): the app hands
 *  each tap over once. */
let pendingOpen: number | null = null

function listening(): boolean {
  return eventHandlers.size > 0 || openHandlers.size > 0
}

/** The conversation of an `open-conversation` event (`{"conversationId"}`),
 *  or null for anything else. */
function conversationIdOf(data: unknown): number | null {
  if (typeof data !== "string") return null
  try {
    const value: unknown = JSON.parse(data)
    if (typeof value !== "object" || value === null) return null
    const id = (value as { conversationId?: unknown }).conversationId
    return typeof id === "number" && Number.isSafeInteger(id) && id > 0
      ? id
      : null
  } catch {
    return null
  }
}

function openEvents(): void {
  if (eventSource || !listening()) return
  // The WebView opens a dropped stream again by itself, with the id of the
  // last event, and the app replays what came meanwhile.
  const source = new EventSource(`${NATIVE_PATH}/events`)
  for (const name of EVENT_NAMES) {
    source.addEventListener(name, () => {
      for (const handler of [...eventHandlers]) {
        try {
          handler(name)
        } catch (err) {
          console.error("[native] an event handler threw:", err)
        }
      }
    })
  }
  source.addEventListener("open-conversation", (event) => {
    const conversationId = conversationIdOf((event as MessageEvent).data)
    if (conversationId === null) return
    if (openHandlers.size === 0) {
      pendingOpen = conversationId
      return
    }
    for (const handler of [...openHandlers]) {
      try {
        handler(conversationId)
      } catch (err) {
        console.error("[native] an open handler threw:", err)
      }
    }
  })
  eventSource = source
}

function closeEventsIfUnused(): void {
  if (listening()) return
  eventSource?.close()
  eventSource = null
}

/**
 * Calls `handler` with each event the app sends (`resumed`: back in the
 * foreground; `tunnel-ready`: the relay tunnel is up again). Nothing outside
 * the app or with an app that sends none. Returns the unsubscribe.
 */
export function subscribeNativeEvents(
  handler: (event: NativeShellEvent) => void
): () => void {
  if (!isNativeShell()) return () => {}
  eventHandlers.add(handler)
  let live = true
  void hasNativeFeature("events").then((offered) => {
    if (offered && live) openEvents()
  })
  return () => {
    live = false
    eventHandlers.delete(handler)
    closeEventsIfUnused()
  }
}

/**
 * Calls `handler` with the conversation of each push notification tapped
 * for this computer (`open-conversation`; the app brings this computer's
 * page up first), and at once with one that came before. Nothing outside
 * the app or with an app that sends no events. Returns the unsubscribe.
 */
export function subscribeNativeOpenConversation(
  handler: (conversationId: number) => void
): () => void {
  if (!isNativeShell()) return () => {}
  openHandlers.add(handler)
  if (pendingOpen !== null) {
    const conversationId = pendingOpen
    pendingOpen = null
    handler(conversationId)
  }
  let live = true
  void hasNativeFeature("events").then((offered) => {
    if (offered && live) openEvents()
  })
  return () => {
    live = false
    openHandlers.delete(handler)
    closeEventsIfUnused()
  }
}
