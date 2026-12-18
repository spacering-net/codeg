import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const call = vi.fn<(command: string, args?: unknown) => Promise<unknown>>()

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({
    call: (command: string, args?: unknown) => call(command, args),
  }),
}))

import type { PushStatus } from "./push-api"
import { relayPushHandles, resetRelayPushStateForTests } from "./push-state"
import {
  PushSetupError,
  base64UrlDecode,
  base64UrlEncode,
  disablePush,
  enablePush,
  pushSupported,
} from "./push-subscription"
import {
  FAKE_AUTH_B64U,
  FAKE_ENDPOINT,
  FAKE_P256DH_B64U,
  installFakePush,
  uninstallFakePush,
  type FakePush,
} from "./push-testing"
import { enterRelayShell, leaveRelayShell } from "./testing"

// 0x04 followed by 1..64: an uncompressed point's shape, with a `-` in its
// b64u form so the decoder's alphabet is exercised.
const VAPID_KEY =
  "BAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0-P0A"
const VAPID_BYTES = new Uint8Array([
  4,
  ...Array.from({ length: 64 }, (_, i) => i + 1),
])

const ON: PushStatus = {
  subscribed: true,
  events: ["turn_complete", "permission_request"],
  hideContent: true,
  lastOkAt: null,
  lastError: null,
  expired: false,
}
const OFF: PushStatus = { ...ON, subscribed: false, events: [] }

let push: FakePush

beforeEach(() => {
  enterRelayShell(null)
  push = installFakePush()
  resetRelayPushStateForTests()
  call.mockReset()
  call.mockImplementation(async (command: string) => {
    switch (command) {
      case "push_vapid_key":
        return { key: VAPID_KEY }
      case "push_subscribe":
        return ON
      case "push_unsubscribe":
        return OFF
      default:
        throw new Error(`unexpected command ${command}`)
    }
  })
})

afterEach(() => {
  uninstallFakePush()
  leaveRelayShell()
  vi.useRealTimers()
})

describe("base64url", () => {
  it("round-trips without padding and with the URL alphabet", () => {
    const bytes = new Uint8Array([0xfb, 0xff, 0xbf])
    expect(base64UrlEncode(bytes)).toBe("-_-_")
    expect(Array.from(base64UrlDecode("-_-_"))).toEqual([0xfb, 0xff, 0xbf])
    expect(Array.from(base64UrlDecode(VAPID_KEY))).toEqual(
      Array.from(VAPID_BYTES)
    )
  })
})

describe("pushSupported", () => {
  it("needs the Shell, the Push API and a service worker", () => {
    expect(pushSupported()).toBe(true)

    leaveRelayShell()
    expect(pushSupported()).toBe(false)
    enterRelayShell(null)

    delete (navigator as { serviceWorker?: unknown }).serviceWorker
    expect(pushSupported()).toBe(false)
  })

  it("is off without PushManager, as in an iOS Safari tab", () => {
    uninstallFakePush()
    expect(pushSupported()).toBe(false)
  })
})

describe("enablePush", () => {
  it("asks permission, subscribes the Shell's worker with the Host's key and hands the subscription over", async () => {
    const status = await enablePush({
      events: ["turn_complete", "permission_request"],
      hideContent: true,
    })

    expect(push.requestPermission).toHaveBeenCalledTimes(1)
    expect(push.subscribe).toHaveBeenCalledTimes(1)
    const options = push.subscribe.mock.calls[0][0]
    expect(options.userVisibleOnly).toBe(true)
    expect(Array.from(options.applicationServerKey as Uint8Array)).toEqual(
      Array.from(VAPID_BYTES)
    )
    expect(call).toHaveBeenCalledWith("push_subscribe", {
      endpoint: FAKE_ENDPOINT,
      p256dh: FAKE_P256DH_B64U,
      auth: FAKE_AUTH_B64U,
      events: ["turn_complete", "permission_request"],
      hideContent: true,
    })
    expect(status).toEqual(ON)
    // The answer reaches the desktop-notification gate.
    expect(relayPushHandles("turn_complete")).toBe(true)
  })

  it("raises the prompt before anything is awaited", async () => {
    // A prompt only shows with the click's activation, so it must be asked
    // for synchronously, inside the handler.
    const pending = enablePush({ events: ["error"], hideContent: false })
    expect(push.requestPermission).toHaveBeenCalledTimes(1)
    await pending
  })

  it("stops when the user refuses, without subscribing", async () => {
    push.requestPermission.mockResolvedValue("denied")

    const outcome = enablePush({ events: ["error"], hideContent: false })

    await expect(outcome).rejects.toBeInstanceOf(PushSetupError)
    await expect(outcome).rejects.toMatchObject({ code: "permission_denied" })
    expect(push.subscribe).not.toHaveBeenCalled()
    expect(call).not.toHaveBeenCalledWith("push_subscribe", expect.anything())
  })

  it("tells a dismissed prompt apart from a refusal", async () => {
    push.requestPermission.mockResolvedValue("default")

    await expect(
      enablePush({ events: ["error"], hideContent: false })
    ).rejects.toMatchObject({ code: "permission_dismissed" })
    expect(push.subscribe).not.toHaveBeenCalled()
  })

  it("replaces a subscription made under another key", async () => {
    const stale = push.seed(new Uint8Array(65).fill(9))

    await enablePush({ events: ["error"], hideContent: false })

    expect(stale.unsubscribe).toHaveBeenCalledTimes(1)
    expect(push.current()).not.toBe(stale)
    expect(call).toHaveBeenCalledWith(
      "push_subscribe",
      expect.objectContaining({ endpoint: FAKE_ENDPOINT })
    )
  })

  it("reuses a subscription made under the same key", async () => {
    const existing = push.seed(VAPID_BYTES)

    await enablePush({ events: ["error"], hideContent: false })

    expect(existing.unsubscribe).not.toHaveBeenCalled()
    expect(push.current()).toBe(existing)
  })

  it("replaces a same-key subscription the Host found expired", async () => {
    const expired = push.seed(VAPID_BYTES)

    await enablePush({ events: ["error"], hideContent: false, renew: true })

    expect(expired.unsubscribe).toHaveBeenCalledTimes(1)
    expect(push.current()).not.toBe(expired)
    expect(push.current()).not.toBeNull()
  })

  it("fails instead of hanging when no service worker serves the page", async () => {
    vi.useFakeTimers()
    Object.defineProperty(navigator, "serviceWorker", {
      value: { ready: new Promise(() => {}) },
      configurable: true,
    })

    const outcome = enablePush({ events: ["error"], hideContent: false })
    const settled = outcome.then(
      () => null,
      (err: unknown) => err
    )
    // The wait starts once the prompt has been answered.
    await vi.waitFor(() => expect(vi.getTimerCount()).toBeGreaterThan(0))
    await vi.advanceTimersByTimeAsync(10_000)

    await expect(settled).resolves.toMatchObject({ code: "no_service_worker" })
  })
})

describe("disablePush", () => {
  it("has the Host forget the subscription, then drops it in the browser", async () => {
    await enablePush({ events: ["error"], hideContent: false })
    const subscription = push.current()
    expect(subscription).not.toBeNull()

    const status = await disablePush()

    expect(call).toHaveBeenCalledWith("push_unsubscribe", undefined)
    expect(subscription?.unsubscribe).toHaveBeenCalledTimes(1)
    expect(push.current()).toBeNull()
    expect(status).toEqual(OFF)
    expect(relayPushHandles("turn_complete")).toBe(false)
  })

  it("keeps the browser's subscription when the Host could not drop it", async () => {
    await enablePush({ events: ["error"], hideContent: false })
    const subscription = push.current()
    call.mockRejectedValueOnce(new Error("offline"))

    await expect(disablePush()).rejects.toThrow("offline")

    expect(subscription?.unsubscribe).not.toHaveBeenCalled()
    expect(push.current()).toBe(subscription)
  })
})
