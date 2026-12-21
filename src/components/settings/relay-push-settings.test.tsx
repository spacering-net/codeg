import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const call = vi.fn<(command: string, args?: unknown) => Promise<unknown>>()
const toastError = vi.fn()

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({
    call: (command: string, args?: unknown) => call(command, args),
  }),
}))
vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: (...args: unknown[]) => toastError(...args),
  },
}))

import enMessages from "@/i18n/messages/en.json"
import { resetNativeShellForTests } from "@/lib/native-shell"
import type { PushStatus, PushTestResult } from "@/lib/relay/push-api"
import { resetRelayPushStateForTests } from "@/lib/relay/push-state"
import { base64UrlDecode } from "@/lib/relay/push-subscription"
import {
  FAKE_ENDPOINT,
  installFakePush,
  uninstallFakePush,
  type FakePush,
} from "@/lib/relay/push-testing"
import { enterRelayShell, leaveRelayShell } from "@/lib/relay/testing"

import { RelayPushSettingsSection } from "./relay-push-settings"

const VAPID_KEY =
  "BAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0-P0A"

const OFF: PushStatus = {
  subscribed: false,
  events: [],
  hideContent: false,
  lastOkAt: null,
  lastError: null,
  expired: false,
}
const ALL_EVENTS = [
  "turn_complete",
  "permission_request",
  "question_request",
  "error",
]
const ON: PushStatus = { ...OFF, subscribed: true, events: ALL_EVENTS }

let push: FakePush
let status: PushStatus
let testResult: PushTestResult

function renderSection() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RelayPushSettingsSection />
    </NextIntlClientProvider>
  )
}

function masterSwitch() {
  return screen.getByRole("switch", { name: "Push to this device" })
}

/** The time as the section shows it, with the narrow no-break spaces ICU puts
 *  in it collapsed the way Testing Library normalizes the page's text. */
function formatted(at: number) {
  return new Intl.DateTimeFormat("en", {
    dateStyle: "medium",
    timeStyle: "short",
  })
    .format(new Date(at))
    .replace(/\s+/g, " ")
}

beforeEach(() => {
  enterRelayShell(null)
  push = installFakePush()
  resetRelayPushStateForTests()
  toastError.mockReset()
  status = OFF
  testResult = { ok: true, status: 201, error: null }
  call.mockReset()
  call.mockImplementation(async (command: string, args?: unknown) => {
    switch (command) {
      case "push_get_status":
        return status
      case "push_vapid_key":
        return { key: VAPID_KEY }
      case "push_subscribe": {
        const { events, hideContent } = args as PushStatus
        status = { ...ON, events, hideContent }
        return status
      }
      case "push_unsubscribe":
        status = OFF
        return status
      case "push_settings": {
        const { events, hideContent } = args as PushStatus
        status = { ...status, events, hideContent }
        return status
      }
      case "push_test":
        return testResult
      default:
        throw new Error(`unexpected command ${command}`)
    }
  })
})

afterEach(() => {
  uninstallFakePush()
  leaveRelayShell()
})

describe("RelayPushSettingsSection", () => {
  it("renders nothing outside the relay Shell", () => {
    leaveRelayShell()
    const { container } = renderSection()

    expect(container).toBeEmptyDOMElement()
    expect(call).not.toHaveBeenCalled()
  })

  /** Inside the Shell but without the Push API: no switch that cannot
   *  work, but the reason. */
  it("says push is unavailable where the browser has no Push API", async () => {
    uninstallFakePush()
    renderSection()

    expect(
      await screen.findByText(enMessages.RelayPushSettings.unsupported)
    ).toBeInTheDocument()
    expect(screen.queryByRole("switch")).toBeNull()
    expect(call).not.toHaveBeenCalled()
  })

  /** iOS gives push only to a web app on the Home Screen: a Safari tab is
   *  told how to get there. */
  it("tells iOS Safari to add the page to the Home Screen first", async () => {
    uninstallFakePush()
    const ua = vi
      .spyOn(navigator, "userAgent", "get")
      .mockReturnValue(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) Safari/604.1"
      )
    try {
      renderSection()
      expect(
        await screen.findByText(enMessages.RelayPushSettings.homeScreenRequired)
      ).toBeInTheDocument()
      expect(screen.queryByRole("switch")).toBeNull()
    } finally {
      ua.mockRestore()
    }
  })

  it("states the platform limits whether or not push is on", async () => {
    renderSection()

    await waitFor(() => expect(masterSwitch()).toBeEnabled())
    expect(masterSwitch()).not.toBeChecked()
    expect(screen.getByText(/iOS needs 16\.4 or later/)).toBeInTheDocument()
    expect(screen.getByText(/FCM/)).toBeInTheDocument()
  })

  it("turns push on: permission, subscription, then every event", async () => {
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeEnabled())

    fireEvent.click(masterSwitch())

    // Asked inside the click itself, where the browser allows the prompt.
    expect(push.requestPermission).toHaveBeenCalledTimes(1)
    await waitFor(() => expect(masterSwitch()).toBeChecked())
    expect(call).toHaveBeenCalledWith(
      "push_subscribe",
      expect.objectContaining({
        endpoint: FAKE_ENDPOINT,
        events: ALL_EVENTS,
        hideContent: false,
      })
    )
    for (const label of [
      "Turn Complete",
      "Permission Request",
      "Agent Question",
      "Agent Error",
    ]) {
      expect(screen.getByRole("switch", { name: label })).toBeChecked()
    }
  })

  it("explains a refused permission and stays off", async () => {
    push.requestPermission.mockResolvedValue("denied")
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeEnabled())

    fireEvent.click(masterSwitch())

    await waitFor(() => expect(toastError).toHaveBeenCalledTimes(1))
    expect(toastError).toHaveBeenCalledWith("Couldn't turn on push", {
      description: expect.stringMatching(/blocked/),
    })
    expect(masterSwitch()).not.toBeChecked()
    expect(push.subscribe).not.toHaveBeenCalled()
  })

  it("turns push off on the Host and in the browser", async () => {
    status = ON
    push.seed(new Uint8Array(65).fill(4))
    const subscription = push.current()
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeChecked())

    fireEvent.click(masterSwitch())

    await waitFor(() => expect(masterSwitch()).not.toBeChecked())
    expect(call).toHaveBeenCalledWith("push_unsubscribe", undefined)
    expect(subscription?.unsubscribe).toHaveBeenCalledTimes(1)
    expect(
      screen.queryByRole("switch", { name: "Turn Complete" })
    ).not.toBeInTheDocument()
  })

  it("saves one event's switch and the content setting", async () => {
    status = ON
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeChecked())

    fireEvent.click(screen.getByRole("switch", { name: "Agent Error" }))

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("push_settings", {
        events: ["turn_complete", "permission_request", "question_request"],
        hideContent: false,
      })
    )
    await waitFor(() =>
      expect(screen.getByRole("switch", { name: "Agent Error" })).toBeEnabled()
    )

    fireEvent.click(
      screen.getByRole("switch", { name: "Hide notification contents" })
    )

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("push_settings", {
        events: ["turn_complete", "permission_request", "question_request"],
        hideContent: true,
      })
    )
  })

  it("shows what a test push came to", async () => {
    status = ON
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeChecked())

    fireEvent.click(screen.getByRole("button", { name: "Send a test push" }))

    expect(
      await screen.findByText("Sent; the push service accepted it.")
    ).toBeInTheDocument()

    testResult = { ok: false, status: 503, error: "Service Unavailable" }
    fireEvent.click(screen.getByRole("button", { name: "Send a test push" }))

    expect(
      await screen.findByText("Not sent: Service Unavailable (503)")
    ).toBeInTheDocument()
  })

  it("shows a test push the push service never answered", async () => {
    status = ON
    testResult = { ok: false, status: null, error: null }
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeChecked())

    fireEvent.click(screen.getByRole("button", { name: "Send a test push" }))

    expect(
      await screen.findByText("Not sent: the push service couldn't be reached")
    ).toBeInTheDocument()
  })

  it("shows the last failure with its time and reason", async () => {
    const at = Date.UTC(2026, 11, 15, 13, 14)
    status = {
      ...ON,
      lastOkAt: at - 60_000,
      lastError: { message: "push service answered 503", at },
    }
    renderSection()

    expect(
      await screen.findByText(
        `Last push failed: ${formatted(at)} · push service answered 503`
      )
    ).toBeInTheDocument()
  })

  it("hides a failure the push service has since recovered from", async () => {
    const at = Date.UTC(2026, 11, 15, 13, 14)
    status = {
      ...ON,
      lastOkAt: at + 60_000,
      lastError: { message: "push service answered 503", at },
    }
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeChecked())

    expect(screen.queryByText(/Last push failed/)).not.toBeInTheDocument()
  })

  it("asks to turn push on again once the subscription expired", async () => {
    const at = Date.UTC(2026, 11, 15, 13, 14)
    status = {
      ...ON,
      expired: true,
      lastError: { message: "410", at },
    }
    // The browser still holds the dead subscription under the same key.
    const dead = push.seed(base64UrlDecode(VAPID_KEY))
    renderSection()

    expect(
      await screen.findByText(
        `Last push failed: ${formatted(at)} · The subscription has expired. Turn push on again.`
      )
    ).toBeInTheDocument()
    // Nothing is delivered, so the switch shows off and turning it on
    // subscribes afresh.
    expect(masterSwitch()).not.toBeChecked()

    fireEvent.click(masterSwitch())

    await waitFor(() => expect(masterSwitch()).toBeChecked())
    expect(call).toHaveBeenCalledWith(
      "push_subscribe",
      expect.objectContaining({ events: ALL_EVENTS })
    )
    expect(dead.unsubscribe).toHaveBeenCalledTimes(1)
    expect(push.current()).not.toBe(dead)
  })
})

/** Inside the Codeg app (`isNativeShell`): no Web Push; the app's push. */
describe("RelayPushSettingsSection in the Codeg app", () => {
  const w = window as unknown as Record<string, unknown>
  const M = enMessages.RelayPushSettings

  let features: string[]
  let appPush: { permission: string; enabled: boolean }
  let appAnswer: { status: number; body: unknown } | null
  let appPosts: unknown[]

  function answer(body: unknown, status = 200) {
    return {
      ok: status >= 200 && status < 300,
      status,
      json: async () => body,
    }
  }

  beforeEach(() => {
    // The app's own page: not a relay Shell's frame, and its WebView may
    // well have the Push API.
    leaveRelayShell()
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
    resetNativeShellForTests()
    features = ["events", "push"]
    appPush = { permission: "granted", enabled: false }
    appAnswer = null
    appPosts = []
    vi.stubGlobal(
      "EventSource",
      class {
        addEventListener() {}
        close() {}
      }
    )
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url.endsWith("/__codeg_native/v1/info")) {
          return answer({
            contract: 1,
            app: { version: "2.0.0", platform: "ios" },
            host: { id: "h1", name: "Mac" },
            features,
          })
        }
        if (url.endsWith("/__codeg_native/v1/push")) {
          if (init?.method !== "POST") return answer(appPush)
          const body = JSON.parse(String(init.body)) as { enabled: boolean }
          appPosts.push(body)
          if (appAnswer) return answer(appAnswer.body, appAnswer.status)
          appPush = { ...appPush, enabled: body.enabled }
          status = body.enabled
            ? { ...ON, kind: "native" }
            : { ...OFF, kind: "web" }
          return answer(status)
        }
        return answer({}, 404)
      })
    )
  })

  afterEach(() => {
    delete w.__CODEG_MOBILE__
    resetNativeShellForTests()
    vi.unstubAllGlobals()
  })

  it("shows nothing when the app offers no push, and never Web Push", async () => {
    features = ["events"]
    const { container } = renderSection()

    await waitFor(() => expect(fetch).toHaveBeenCalled())
    expect(container).toBeEmptyDOMElement()
    expect(call).not.toHaveBeenCalled()
    expect(push.current()).toBeNull()
  })

  it("turns the app's push on and off through the app", async () => {
    renderSection()

    expect(await screen.findByText(M.nativeDescription)).toBeInTheDocument()
    expect(screen.getByText(M.nativeLimitations)).toBeInTheDocument()
    await waitFor(() => expect(masterSwitch()).toBeEnabled())
    expect(masterSwitch()).not.toBeChecked()

    fireEvent.click(masterSwitch())

    await waitFor(() => expect(masterSwitch()).toBeChecked())
    expect(appPosts).toEqual([{ enabled: true }])
    // The computer's settings for this phone are edited directly.
    expect(
      await screen.findByRole("switch", { name: M.hideContent })
    ).toBeInTheDocument()
    // No Web Push was set up: the app holds the keys.
    expect(call).not.toHaveBeenCalledWith("push_vapid_key", undefined)
    expect(call).not.toHaveBeenCalledWith("push_subscribe", expect.anything())
    expect(push.current()).toBeNull()

    fireEvent.click(screen.getByRole("switch", { name: M.hideContent }))
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "push_settings",
        expect.objectContaining({ hideContent: true })
      )
    )

    fireEvent.click(masterSwitch())
    await waitFor(() => expect(masterSwitch()).not.toBeChecked())
    expect(appPosts).toEqual([{ enabled: true }, { enabled: false }])
  })

  it("says why when the system has notifications off", async () => {
    appPush = { permission: "denied", enabled: true }
    status = { ...OFF, kind: "web" }
    renderSection()

    expect(
      await screen.findByText(M.nativePermissionDenied)
    ).toBeInTheDocument()
    // The switch stays the person's: on.
    expect(masterSwitch()).toBeChecked()
  })

  it("says the phone has no push service and offers no switch to use", async () => {
    appPush = { permission: "unsupported", enabled: false }
    renderSection()

    expect(await screen.findByText(M.nativeUnsupported)).toBeInTheDocument()
    expect(masterSwitch()).toBeDisabled()
  })

  it("reports what the app could not do", async () => {
    appAnswer = { status: 409, body: { error: "permission_denied" } }
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeEnabled())

    fireEvent.click(masterSwitch())

    await waitFor(() =>
      expect(toastError).toHaveBeenCalledWith(M.enableFailed, {
        description: M.nativePermissionDenied,
      })
    )
    expect(masterSwitch()).not.toBeChecked()
  })

  it.each([
    ["no_token", M.nativeNoToken],
    ["rate_limited", M.nativeRateLimited],
    ["gateway", M.nativeGatewayFailed],
    // A code the page has no words for is shown as it came.
    ["storage", "storage"],
  ])("words the app's %s refusal", async (code, description) => {
    appAnswer = { status: 503, body: { error: code } }
    renderSection()
    await waitFor(() => expect(masterSwitch()).toBeEnabled())

    fireEvent.click(masterSwitch())

    await waitFor(() =>
      expect(toastError).toHaveBeenCalledWith(M.enableFailed, { description })
    )
  })

  it("tells an expired subscription the app renews", async () => {
    appPush = { permission: "granted", enabled: true }
    status = { ...ON, kind: "native", expired: true }
    renderSection()

    expect(await screen.findByText(M.nativeExpired)).toBeInTheDocument()
  })
})
