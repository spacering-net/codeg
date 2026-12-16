// The browser half of push to this device: the permission prompt and the
// subscription with the Shell's service worker, on top of the Host's push
// API.
//
// Inside the relay Shell the app's frame shares the Shell's origin, so the
// service worker serving it is the Shell's (scope `/`). That worker shows the
// pushes; this module only subscribes it.

import { isRelayEmbedded } from "./embedded"
import {
  getPushVapidKey,
  subscribePush,
  unsubscribePush,
  type PushStatus,
} from "./push-api"
import type { PushEventId } from "./push-state"

// `serviceWorker.ready` never settles on a page no worker controls; a stuck
// switch is worse than an error saying so.
const SERVICE_WORKER_TIMEOUT_MS = 10_000

export type PushSetupErrorCode =
  /** The user (or the browser, for this site) refused notifications. */
  | "permission_denied"
  /** The prompt was dismissed without an answer. */
  | "permission_dismissed"
  /** No service worker serves this page. */
  | "no_service_worker"

export class PushSetupError extends Error {
  readonly code: PushSetupErrorCode

  constructor(code: PushSetupErrorCode) {
    super(code)
    this.name = "PushSetupError"
    this.code = code
  }
}

/**
 * Whether this page can offer push at all: inside the relay Shell, with the
 * Push API and a service worker. iOS exposes `PushManager` only to a web app
 * added to the Home Screen, so a Safari tab is not offered a switch that
 * cannot work.
 */
export function pushSupported(): boolean {
  if (typeof window === "undefined") return false
  return (
    isRelayEmbedded() &&
    "PushManager" in window &&
    "Notification" in window &&
    typeof navigator !== "undefined" &&
    "serviceWorker" in navigator
  )
}

export function base64UrlEncode(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)
  let binary = ""
  for (const byte of view) binary += String.fromCharCode(byte)
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")
}

export function base64UrlDecode(text: string): Uint8Array<ArrayBuffer> {
  const base64 = text.replace(/-/g, "+").replace(/_/g, "/")
  const padded = base64 + "=".repeat((4 - (base64.length % 4)) % 4)
  const binary = atob(padded)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i)
  return bytes
}

function sameBytes(a: ArrayBuffer | null, b: Uint8Array): boolean {
  if (!a || a.byteLength !== b.byteLength) return false
  const view = new Uint8Array(a)
  return view.every((byte, i) => byte === b[i])
}

async function getRegistration(): Promise<ServiceWorkerRegistration> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(
      () => reject(new PushSetupError("no_service_worker")),
      SERVICE_WORKER_TIMEOUT_MS
    )
  })
  try {
    return await Promise.race([navigator.serviceWorker.ready, timeout])
  } finally {
    clearTimeout(timer)
  }
}

/**
 * Turn push on for this device. Call it straight from the click handler:
 * browsers only show the permission prompt for a page with user activation,
 * and awaiting anything before it would spend that.
 */
export async function enablePush(options: {
  events: PushEventId[]
  hideContent: boolean
  /** The Host found the current subscription expired: the browser may still
   *  hand back that same dead endpoint, so drop it and subscribe afresh. */
  renew?: boolean
}): Promise<PushStatus> {
  // Asked for alongside the prompt rather than after it, so the subscribe
  // that follows the user's answer is not one more round trip away from it.
  const keyRequest = getPushVapidKey()
  // Awaited below; a failure surfaces there, not as an unhandled rejection
  // while the prompt is open.
  keyRequest.catch(() => {})

  const permission = await Notification.requestPermission()
  if (permission === "denied") throw new PushSetupError("permission_denied")
  if (permission !== "granted") {
    throw new PushSetupError("permission_dismissed")
  }

  const registration = await getRegistration()
  const key = base64UrlDecode(await keyRequest)

  // A subscription made under another key (the Host's VAPID key changed, or
  // another Host used this origin before) cannot be reused, and subscribing
  // over it fails; an identical one is simply returned again, which is only
  // wanted while it still delivers.
  const existing = await registration.pushManager.getSubscription()
  if (
    existing &&
    (options.renew || !sameBytes(existing.options.applicationServerKey, key))
  ) {
    await existing.unsubscribe()
  }

  const subscription = await registration.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: key,
  })
  const p256dh = subscription.getKey("p256dh")
  const auth = subscription.getKey("auth")
  if (!p256dh || !auth) {
    throw new Error("The browser's push subscription has no encryption keys")
  }

  return subscribePush({
    endpoint: subscription.endpoint,
    p256dh: base64UrlEncode(p256dh),
    auth: base64UrlEncode(auth),
    events: options.events,
    hideContent: options.hideContent,
  })
}

/**
 * Turn push off for this device: the Host forgets the subscription first, so
 * nothing more is sent, then the browser drops it. A failure on the Host's
 * side leaves the browser's subscription in place, so push stays as it was.
 */
export async function disablePush(): Promise<PushStatus> {
  const status = await unsubscribePush()
  try {
    const registration = await getRegistration()
    const subscription = await registration.pushManager.getSubscription()
    await subscription?.unsubscribe()
  } catch {
    // The Host no longer pushes to it; a subscription the browser kept is
    // inert and replaced by the next one.
  }
  return status
}
