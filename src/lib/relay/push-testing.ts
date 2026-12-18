// Test doubles for the browser's Push API as the Shell's page offers it: a
// permission prompt, and a service worker whose `pushManager` keeps one
// subscription. Used by tests only; nothing in the app imports this module.

import { vi, type Mock } from "vitest"

/** The subscription's keys the fake hands out (65-byte point, 16-byte
 *  secret), and their b64u forms as the Host receives them. */
export const FAKE_P256DH = new Uint8Array(65).fill(4)
export const FAKE_AUTH = new Uint8Array(16).fill(7)
export const FAKE_P256DH_B64U =
  "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ"
export const FAKE_AUTH_B64U = "BwcHBwcHBwcHBwcHBwcHBw"
export const FAKE_ENDPOINT = "https://fcm.googleapis.com/fcm/send/device-1"

export class FakePushSubscription {
  readonly endpoint: string
  readonly options: {
    applicationServerKey: ArrayBuffer | null
    userVisibleOnly: boolean
  }
  readonly unsubscribe: Mock<() => Promise<boolean>>

  constructor(
    endpoint: string,
    key: ArrayBuffer | null,
    onUnsubscribe: (subscription: FakePushSubscription) => void
  ) {
    this.endpoint = endpoint
    this.options = { applicationServerKey: key, userVisibleOnly: true }
    this.unsubscribe = vi.fn(async () => {
      onUnsubscribe(this)
      return true
    })
  }

  getKey(name: string): ArrayBuffer | null {
    if (name === "p256dh") return FAKE_P256DH.slice().buffer
    if (name === "auth") return FAKE_AUTH.slice().buffer
    return null
  }
}

export interface FakePush {
  requestPermission: Mock<() => Promise<NotificationPermission>>
  getSubscription: Mock<() => Promise<FakePushSubscription | null>>
  subscribe: Mock<
    (options: PushSubscriptionOptionsInit) => Promise<FakePushSubscription>
  >
  /** The subscription the push manager holds now. */
  current(): FakePushSubscription | null
  /** Pretend an earlier subscription exists, made under `key`. */
  seed(key: Uint8Array): FakePushSubscription
}

/**
 * Give this page the Push API: `PushManager`, `Notification` and a service
 * worker that is ready at once. Undo with {@link uninstallFakePush}.
 */
export function installFakePush(): FakePush {
  let current: FakePushSubscription | null = null
  const dropped = (subscription: FakePushSubscription) => {
    if (current === subscription) current = null
  }
  const make = (key: ArrayBuffer | null) =>
    new FakePushSubscription(FAKE_ENDPOINT, key, dropped)

  const requestPermission = vi.fn(
    async (): Promise<NotificationPermission> => "granted"
  )
  const getSubscription = vi.fn(
    async (): Promise<FakePushSubscription | null> => current
  )
  const subscribe = vi.fn(async (options: PushSubscriptionOptionsInit) => {
    const key = options.applicationServerKey
    const bytes = key instanceof Uint8Array ? key.slice().buffer : null
    // Like the browser: the same key returns the same subscription.
    if (current && sameKey(current.options.applicationServerKey, bytes)) {
      return current
    }
    if (current) throw new Error("InvalidStateError: another key")
    current = make(bytes)
    return current
  })

  vi.stubGlobal("PushManager", class {})
  vi.stubGlobal("Notification", { requestPermission, permission: "default" })
  Object.defineProperty(navigator, "serviceWorker", {
    value: {
      ready: Promise.resolve({
        pushManager: { getSubscription, subscribe },
      }),
    },
    configurable: true,
  })

  return {
    requestPermission,
    getSubscription,
    subscribe,
    current: () => current,
    seed: (key) => {
      current = make(key.slice().buffer)
      return current
    },
  }
}

function sameKey(a: ArrayBuffer | null, b: ArrayBuffer | null): boolean {
  if (!a || !b || a.byteLength !== b.byteLength) return false
  const left = new Uint8Array(a)
  const right = new Uint8Array(b)
  return left.every((byte, i) => byte === right[i])
}

/** Undo {@link installFakePush}. */
export function uninstallFakePush(): void {
  vi.unstubAllGlobals()
  delete (navigator as { serviceWorker?: unknown }).serviceWorker
}
