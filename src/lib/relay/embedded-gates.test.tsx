// What changes for the app inside a relay Shell beyond its transport: no
// login of its own, no service worker of its own, and no address shown that
// is really the relay's.

import { renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/platform", () => ({
  isDesktop: () => false,
  isLocalDesktop: () => false,
}))
vi.mock("@/lib/api", () => ({
  getWebServerStatus: vi.fn(async () => null),
}))
vi.mock("@/contexts/remote-connection-context", () => ({
  useRemoteConnection: () => null,
}))

import { useHarnessHost } from "@/components/harness/harness-host-label"
import { forgeWebhookUrls } from "@/lib/forge-auto"
import {
  registerAppServiceWorker,
  serviceWorkerEligible,
} from "@/lib/service-worker"
import {
  getCodegToken,
  hasCodegCredentials,
  isProxyAuthenticated,
  probeProxyAuthentication,
  unauthorizedSource,
} from "@/lib/transport/web-auth"

import { enterRelayShell, leaveRelayShell } from "./testing"

const fetchMock = vi.fn()

beforeEach(() => {
  enterRelayShell(null)
  localStorage.setItem("codeg_token", "stale-token")
  vi.stubGlobal("fetch", fetchMock)
  fetchMock.mockReset()
})

afterEach(() => {
  vi.unstubAllGlobals()
  vi.unstubAllEnvs()
  leaveRelayShell()
  localStorage.clear()
})

describe("signing in inside the Shell", () => {
  it("counts as signed in without a token, and sends none", () => {
    expect(hasCodegCredentials()).toBe(true)
    expect(isProxyAuthenticated()).toBe(true)
    expect(getCodegToken()).toBe("")
  })

  it("never asks the server or sends the browser to the login page", async () => {
    await expect(probeProxyAuthentication()).resolves.toBe("proxy")
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("treats any 401 as one a token cannot fix", () => {
    expect(unauthorizedSource('Bearer realm="codeg"')).toBe("proxy")
    expect(unauthorizedSource(null)).toBe("proxy")
  })

  it("is unchanged outside the Shell", () => {
    leaveRelayShell()
    expect(getCodegToken()).toBe("stale-token")
    expect(isProxyAuthenticated()).toBe(false)
    expect(unauthorizedSource('Bearer realm="codeg"')).toBe("codeg")
  })
})

describe("the app's service worker inside the Shell", () => {
  const original = {
    secure: window.isSecureContext,
    api: (navigator as { serviceWorker?: unknown }).serviceWorker,
  }
  const register = vi.fn(async () => ({}))

  beforeEach(() => {
    vi.stubEnv("NODE_ENV", "production")
    Object.defineProperty(window, "isSecureContext", {
      value: true,
      configurable: true,
    })
    Object.defineProperty(navigator, "serviceWorker", {
      value: { register, addEventListener: vi.fn() },
      configurable: true,
    })
    register.mockClear()
  })

  afterEach(() => {
    Object.defineProperty(window, "isSecureContext", {
      value: original.secure,
      configurable: true,
    })
    if (original.api === undefined) {
      delete (navigator as { serviceWorker?: unknown }).serviceWorker
    } else {
      Object.defineProperty(navigator, "serviceWorker", {
        value: original.api,
        configurable: true,
      })
    }
  })

  it("is not registered: the Shell's worker owns the scope", async () => {
    expect(serviceWorkerEligible()).toBe(false)
    await expect(registerAppServiceWorker()).resolves.toBe(false)
    expect(register).not.toHaveBeenCalled()
  })

  it("is still registered outside the Shell", async () => {
    leaveRelayShell()
    expect(serviceWorkerEligible()).toBe(true)
    await expect(registerAppServiceWorker()).resolves.toBe(true)
    expect(register).toHaveBeenCalledTimes(1)
  })
})

describe("addresses inside the Shell", () => {
  it("offers no webhook address: the relay's would never reach the Host", async () => {
    await expect(forgeWebhookUrls()).resolves.toEqual([])
  })

  it("names the Host by neither the relay's host nor its address", () => {
    const host = renderHook(() => useHarnessHost()).result.current
    expect(host).toEqual({ kind: "web", name: "", address: "" })
  })

  it("keeps the page's own address outside the Shell", async () => {
    leaveRelayShell()
    await expect(forgeWebhookUrls()).resolves.toEqual([
      `${window.location.origin}/api/forge_webhook`,
    ])
    const host = renderHook(() => useHarnessHost()).result.current
    expect(host).toEqual({
      kind: "web",
      name: window.location.host,
      address: window.location.origin,
    })
  })
})
