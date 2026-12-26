import { afterEach, describe, expect, it, vi } from "vitest"
import {
  __resetHarnessLinkForTests,
  queueHarnessLink,
  takeHarnessLinkAfterLogin,
} from "@/lib/harness-link"
import {
  __resetSrnResultForTests,
  queueSrnResult,
  takeSrnResultAfterLogin,
} from "@/lib/srn-account/web-result"
import {
  __resetDeviceTokenExchangeForTests,
  codegAuthHeaders,
  deviceNameFromUserAgent,
  deviceRegistrationRefusedFull,
  ensureDeviceToken,
  hasCodegCredentials,
  isDeviceToken,
  isProxyAuthenticated,
  pendingDeviceTokenExchange,
  probeProxyAuthentication,
  redirectToCodegLogin,
  signInWithAccessToken,
  unauthorizedSource,
} from "./web-auth"
import { WebTransport, type TransportWebSocket } from "./web-transport"
import { buildCodegWebSocketProtocols } from "./ws-auth"

afterEach(() => {
  localStorage.clear()
  sessionStorage.clear()
  __resetHarnessLinkForTests()
  __resetSrnResultForTests()
  __resetDeviceTokenExchangeForTests()
  vi.unstubAllGlobals()
  Reflect.deleteProperty(navigator, "locks")
})

// The challenge as fetch reads it from a real 401 response.
const with401 = (challenge?: string) =>
  new Response(null, {
    status: 401,
    headers: challenge ? { "WWW-Authenticate": challenge } : {},
  }).headers.get("www-authenticate")

describe("codegAuthHeaders", () => {
  it("carries the bearer token and asks a proxy for a 401 instead of a redirect", () => {
    expect(codegAuthHeaders("tok")).toEqual({
      Authorization: "Bearer tok",
      "X-Requested-With": "XMLHttpRequest",
    })
  })
})

describe("unauthorizedSource", () => {
  it("attributes a 401 carrying Codeg's challenge to Codeg", () => {
    expect(unauthorizedSource(with401('Bearer realm="codeg"'))).toBe("codeg")
  })

  it("matches the challenge case-insensitively, as HTTP auth schemes are", () => {
    expect(unauthorizedSource(with401('bearer REALM="codeg"'))).toBe("codeg")
  })

  it("attributes a 401 with another challenge to the proxy", () => {
    expect(
      unauthorizedSource(
        with401('Cloudflare-Access resource_metadata="https://x.test/m"')
      )
    ).toBe("proxy")
  })

  it("attributes a 401 with no challenge at all to the proxy", () => {
    expect(unauthorizedSource(with401())).toBe("proxy")
  })

  it("does not take another realm's bearer challenge for Codeg's", () => {
    expect(unauthorizedSource(with401('Bearer realm="codeg-other"'))).toBe(
      "proxy"
    )
  })
})

describe("proxy authentication (CODEG_AUTH=proxy-jwt)", () => {
  it("sends no Authorization header when there is no token", () => {
    expect(codegAuthHeaders("")).toEqual({
      "X-Requested-With": "XMLHttpRequest",
    })
  })

  it("counts a token or a proxy sign-in as credentials", () => {
    expect(hasCodegCredentials()).toBe(false)
    localStorage.setItem("codeg_token", "tok")
    expect(hasCodegCredentials()).toBe(true)
    localStorage.clear()
    localStorage.setItem("codeg_proxy_auth", "1")
    expect(hasCodegCredentials()).toBe(true)
  })

  it("attributes every 401 to the proxy while signed in through it without a token", () => {
    localStorage.setItem("codeg_proxy_auth", "1")
    // No token to re-enter: only the proxy's login can help.
    expect(unauthorizedSource('Bearer realm="codeg"')).toBe("proxy")
    localStorage.setItem("codeg_token", "tok")
    expect(unauthorizedSource('Bearer realm="codeg"')).toBe("codeg")
  })

  it("marks the browser proxy-authenticated when the server admits it without a token", async () => {
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, status: 200 })
    vi.stubGlobal("fetch", fetchMock)
    await expect(probeProxyAuthentication()).resolves.toBe("proxy")
    expect(isProxyAuthenticated()).toBe(true)
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe("/api/health")
    expect(init.headers).not.toHaveProperty("Authorization")
    expect(init.headers).toMatchObject({ "X-Requested-With": "XMLHttpRequest" })
  })

  it("clears the mark when the server wants a token", async () => {
    localStorage.setItem("codeg_proxy_auth", "1")
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({ ok: false, status: 401 })
    )
    await expect(probeProxyAuthentication()).resolves.toBe("unauthorized")
    expect(isProxyAuthenticated()).toBe(false)
  })

  it("gives up on a server that takes the request and never answers", async () => {
    vi.useFakeTimers()
    try {
      vi.stubGlobal(
        "fetch",
        vi.fn(
          (_url: string, init: RequestInit) =>
            new Promise((_resolve, reject) => {
              init.signal?.addEventListener("abort", () =>
                reject(new DOMException("aborted", "AbortError"))
              )
            })
        )
      )
      const probe = probeProxyAuthentication()
      await vi.advanceTimersByTimeAsync(8_000)
      await expect(probe).resolves.toBe("unreachable")
    } finally {
      vi.useRealTimers()
    }
  })

  it("reports an unreachable server without touching the mark", async () => {
    localStorage.setItem("codeg_proxy_auth", "1")
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("Failed")))
    await expect(probeProxyAuthentication()).resolves.toBe("unreachable")
    expect(isProxyAuthenticated()).toBe(true)
  })
})

describe("redirectToCodegLogin", () => {
  /** A page at `path`, whose navigation can be read back. */
  function at(path: string) {
    const location = { ...window.location, pathname: path, href: path }
    vi.stubGlobal("location", location)
    return location
  }

  it("clears the credentials and goes to the login page, as before", () => {
    const location = at("/workspace")
    localStorage.setItem("codeg_token", "tok")
    localStorage.setItem("codeg_proxy_auth", "1")
    redirectToCodegLogin()
    expect(location.href).toBe("/login")
    expect(localStorage.getItem("codeg_token")).toBeNull()
    expect(localStorage.getItem("codeg_proxy_auth")).toBeNull()
  })

  // The login page is reached without the query the workspace was opened
  // with, so a Harness item still waiting to be opened goes along this way.
  it("keeps a Harness item the page has not opened yet for after the login", () => {
    const location = at("/workspace")
    queueHarnessLink("acme/pdf-tools")
    redirectToCodegLogin()
    expect(location.href).toBe("/login")
    expect(takeHarnessLinkAfterLogin()).toBe("acme/pdf-tools")
  })

  // How an SRN sign-in this page came back from ended, not shown yet because
  // the instance turned the browser away, goes along the same way.
  it("keeps an SRN sign-in's result the page has not shown yet", () => {
    at("/workspace")
    queueSrnResult("access_denied")
    redirectToCodegLogin()
    expect(takeSrnResultAfterLogin()).toBe("access_denied")
  })

  it("leaves no item from an earlier redirect behind when none is waiting", () => {
    at("/workspace")
    queueHarnessLink("acme/old")
    redirectToCodegLogin()
    __resetHarnessLinkForTests()

    at("/workspace")
    redirectToCodegLogin()
    expect(takeHarnessLinkAfterLogin()).toBeNull()
  })

  it("does nothing on the login page itself", () => {
    at("/workspace")
    queueHarnessLink("acme/pdf-tools")
    redirectToCodegLogin()
    __resetHarnessLinkForTests()

    const location = at("/login")
    localStorage.setItem("codeg_token", "tok")
    redirectToCodegLogin()
    expect(location.href).toBe("/login")
    expect(localStorage.getItem("codeg_token")).toBe("tok")
    // What the earlier redirect kept is still there for the login to use.
    expect(takeHarnessLinkAfterLogin()).toBe("acme/pdf-tools")
  })
})

// ── Device token exchange ──────────────────────────────────────────────

const registered = (token: string) => ({
  ok: true,
  status: 200,
  json: async () => ({ id: 7, token }),
})

/** A Web Locks stand-in: one holder per name at a time, in request order. */
function installFakeLocks() {
  let tail: Promise<unknown> = Promise.resolve()
  const request = vi.fn((_name: string, callback: () => Promise<unknown>) => {
    const granted = tail.then(() => callback())
    tail = granted.catch(() => undefined)
    return granted
  })
  Object.defineProperty(navigator, "locks", {
    value: { request },
    configurable: true,
  })
  return request
}

/** A second tab: the same storage, its own copy of the module. */
async function anotherTab(): Promise<typeof import("./web-auth")> {
  vi.resetModules()
  return import("./web-auth")
}

describe("device token exchange", () => {
  it("exchanges a stored shared token for this browser's device token", async () => {
    localStorage.setItem("codeg_token", "shared")
    const fetchMock = vi.fn().mockResolvedValue(registered("cdt_device"))
    vi.stubGlobal("fetch", fetchMock)

    await ensureDeviceToken()

    expect(localStorage.getItem("codeg_token")).toBe("cdt_device")
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe("/api/direct_devices_register")
    expect(init.method).toBe("POST")
    expect(init.headers).toMatchObject({ Authorization: "Bearer shared" })
    expect(JSON.parse(init.body)).toEqual({ name: expect.any(String) })
    // Done: nothing left to wait for.
    expect(pendingDeviceTokenExchange()).toBeNull()
  })

  it("leaves a device token, and a browser without a token, alone", async () => {
    const fetchMock = vi.fn()
    vi.stubGlobal("fetch", fetchMock)
    await ensureDeviceToken()
    localStorage.setItem("codeg_token", "cdt_device")
    await ensureDeviceToken()
    expect(pendingDeviceTokenExchange()).toBeNull()
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("keeps the shared token on a network error and tries again on the next load", async () => {
    localStorage.setItem("codeg_token", "shared")
    const fetchMock = vi.fn().mockRejectedValue(new TypeError("Failed"))
    vi.stubGlobal("fetch", fetchMock)

    await ensureDeviceToken()
    expect(localStorage.getItem("codeg_token")).toBe("shared")
    // Not again on this page load: the socket may open with the shared one.
    await ensureDeviceToken()
    expect(pendingDeviceTokenExchange()).toBeNull()
    expect(fetchMock).toHaveBeenCalledTimes(1)

    // The next load.
    __resetDeviceTokenExchangeForTests()
    fetchMock.mockResolvedValue(registered("cdt_device"))
    await ensureDeviceToken()
    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(localStorage.getItem("codeg_token")).toBe("cdt_device")
  })

  it("keeps the shared token when the server fails or refuses", async () => {
    for (const status of [500, 503, 409, 401]) {
      __resetDeviceTokenExchangeForTests()
      localStorage.setItem("codeg_token", "shared")
      vi.stubGlobal(
        "fetch",
        vi.fn().mockResolvedValue({
          ok: false,
          status,
          json: async () => ({}),
        })
      )
      await ensureDeviceToken()
      expect(localStorage.getItem("codeg_token")).toBe("shared")
      // Only a full device list is for the settings page to explain.
      expect(deviceRegistrationRefusedFull()).toBe(status === 409)
    }
    __resetDeviceTokenExchangeForTests()
    expect(deviceRegistrationRefusedFull()).toBe(false)
  })

  it("ignores an answer that is not a device token", async () => {
    localStorage.setItem("codeg_token", "shared")
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(registered("shared-2")))
    await ensureDeviceToken()
    expect(localStorage.getItem("codeg_token")).toBe("shared")
  })

  it("exchanges once for concurrent callers in one tab", async () => {
    localStorage.setItem("codeg_token", "shared")
    const fetchMock = vi.fn().mockResolvedValue(registered("cdt_device"))
    vi.stubGlobal("fetch", fetchMock)
    await Promise.all([
      ensureDeviceToken(),
      ensureDeviceToken(),
      pendingDeviceTokenExchange(),
    ])
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })

  it("exchanges once across tabs with Web Locks", async () => {
    const request = installFakeLocks()
    localStorage.setItem("codeg_token", "shared")
    const fetchMock = vi.fn(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
      return registered("cdt_device")
    })
    vi.stubGlobal("fetch", fetchMock)
    const tabA = await anotherTab()
    const tabB = await anotherTab()

    await Promise.all([tabA.ensureDeviceToken(), tabB.ensureDeviceToken()])

    expect(request).toHaveBeenCalledTimes(2)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    // Both read the one device token.
    expect(tabA.getCodegToken()).toBe("cdt_device")
    expect(tabB.getCodegToken()).toBe("cdt_device")
  })

  it("exchanges once across tabs without Web Locks", async () => {
    expect("locks" in navigator).toBe(false)
    localStorage.setItem("codeg_token", "shared")
    const fetchMock = vi.fn(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
      return registered("cdt_device")
    })
    vi.stubGlobal("fetch", fetchMock)
    const tabA = await anotherTab()
    const tabB = await anotherTab()

    await Promise.all([tabA.ensureDeviceToken(), tabB.ensureDeviceToken()])

    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(localStorage.getItem("codeg_token")).toBe("cdt_device")
    // The marker does not outlive the exchange.
    expect(localStorage.getItem("codeg_token_exchange")).toBeNull()
  })

  it("waits on a fresh marker however long a tab has waited already", async () => {
    vi.useFakeTimers()
    try {
      // Left by a tab that closed mid-exchange: it stops counting just before
      // either tab has waited the marker's lifetime.
      localStorage.setItem("codeg_token_exchange", `${Date.now() - 1_000}:x`)
      localStorage.setItem("codeg_token", "shared")
      const fetchMock = vi.fn(
        () =>
          new Promise((resolve) =>
            setTimeout(() => resolve(registered("cdt_device")), 5_000)
          )
      )
      vi.stubGlobal("fetch", fetchMock)
      const tabA = await anotherTab()
      const tabB = await anotherTab()

      const both = Promise.all([
        tabA.ensureDeviceToken(),
        tabB.ensureDeviceToken(),
      ])
      await vi.advanceTimersByTimeAsync(30_000)
      await both

      expect(fetchMock).toHaveBeenCalledTimes(1)
      expect(localStorage.getItem("codeg_token")).toBe("cdt_device")
    } finally {
      vi.useRealTimers()
    }
  })

  it("signs in with the access token and keeps the device token", async () => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(registered("cdt_new")))
    await signInWithAccessToken("shared")
    expect(localStorage.getItem("codeg_token")).toBe("cdt_new")
  })

  it("does not register again while its device token still works", async () => {
    localStorage.setItem("codeg_token", "cdt_mine")
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, status: 200 })
    vi.stubGlobal("fetch", fetchMock)
    await signInWithAccessToken("shared")
    expect(localStorage.getItem("codeg_token")).toBe("cdt_mine")
    expect(fetchMock).toHaveBeenCalledTimes(1)
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toBe("/api/health")
    expect(init.headers).toMatchObject({ Authorization: "Bearer cdt_mine" })
  })

  it("registers anew when its device was removed", async () => {
    localStorage.setItem("codeg_token", "cdt_removed")
    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockResolvedValueOnce({ ok: false, status: 401 })
        .mockResolvedValue(registered("cdt_new"))
    )
    await signInWithAccessToken("shared")
    expect(localStorage.getItem("codeg_token")).toBe("cdt_new")
  })

  it("sends a removed device back to the token login", () => {
    const location = { ...window.location, pathname: "/workspace", href: "" }
    vi.stubGlobal("location", location)
    localStorage.setItem("codeg_token", "cdt_removed")
    // The server's 401 for a removed device carries Codeg's challenge.
    expect(unauthorizedSource('Bearer realm="codeg"')).toBe("codeg")
    redirectToCodegLogin()
    expect(location.href).toBe("/login")
    expect(localStorage.getItem("codeg_token")).toBeNull()
  })

  it("tells device tokens apart and names the browser", () => {
    expect(isDeviceToken("cdt_abc")).toBe(true)
    expect(isDeviceToken("cdt_")).toBe(false)
    expect(isDeviceToken("0f3a9c")).toBe(false)
    expect(
      deviceNameFromUserAgent(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1"
      )
    ).toBe("Safari on iPhone")
    expect(
      deviceNameFromUserAgent(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
      )
    ).toBe("Chrome on Mac")
    expect(deviceNameFromUserAgent("")).toBe("Browser")
  })
})

describe("device token exchange before the event socket", () => {
  class FakeSocket implements TransportWebSocket {
    static opened: FakeSocket[] = []
    readyState = 0
    onopen: ((event: Event) => void) | null = null
    onmessage: ((event: MessageEvent) => void) | null = null
    onclose: ((event: CloseEvent) => void) | null = null
    onerror: ((event: Event) => void) | null = null
    constructor(
      public url: string,
      public protocols: string[]
    ) {
      FakeSocket.opened.push(this)
    }
    send() {}
    close() {}
  }

  it("opens the socket only once the shared token is exchanged, with the device token", async () => {
    FakeSocket.opened = []
    localStorage.setItem("codeg_token", "shared")
    const register: { answer?: (value: unknown) => void } = {}
    const fetchMock = vi.fn(
      () =>
        new Promise((resolve) => {
          register.answer = resolve
        })
    )
    vi.stubGlobal("fetch", fetchMock)
    const transport = new WebTransport(
      "http://localhost",
      (url, protocols) => new FakeSocket(url, protocols)
    )
    try {
      transport.eventStream()
      await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
      // The register request is out; no socket until it is answered.
      expect(FakeSocket.opened).toHaveLength(0)
      expect(register.answer).toBeDefined()

      register.answer?.(registered("cdt_device"))
      await vi.waitFor(() => expect(FakeSocket.opened).toHaveLength(1))
      expect(FakeSocket.opened[0].protocols).toEqual(
        buildCodegWebSocketProtocols("cdt_device")
      )
    } finally {
      transport.destroy()
    }
  })

  it("opens the socket with the shared token when the exchange fails", async () => {
    FakeSocket.opened = []
    localStorage.setItem("codeg_token", "shared")
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("Failed")))
    const transport = new WebTransport(
      "http://localhost",
      (url, protocols) => new FakeSocket(url, protocols)
    )
    try {
      transport.eventStream()
      await vi.waitFor(() => expect(FakeSocket.opened).toHaveLength(1))
      expect(FakeSocket.opened[0].protocols).toEqual(
        buildCodegWebSocketProtocols("shared")
      )
    } finally {
      transport.destroy()
    }
  })
})
