import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"

import {
  NativePushError,
  applyNativeInsets,
  fetchNativePush,
  hasNativeFeature,
  installNativeDownloads,
  loadNativeShellInfo,
  nativeFeatureNow,
  nativeHaptic,
  openExternalNatively,
  openNativeSwitcher,
  reopenNativeRoute,
  resetNativeShellForTests,
  saveFileNatively,
  setKeepAwake,
  setNativePush,
  shareFileNatively,
  subscribeNativeEvents,
  subscribeNativeOpenConversation,
} from "./native-shell"

const w = window as unknown as Record<string, unknown>

function info(features: string[], platform = "ios") {
  return {
    contract: 1,
    app: { version: "2.0.0", platform },
    host: { id: "h1", name: "Mac" },
    route: "direct",
    features,
  }
}

const json = (body: unknown, status = 200) => ({
  ok: status >= 200 && status < 300,
  status,
  json: async () => body,
})

/** A fetch that answers `/v1/info` with `features`, and records the rest. */
function stubApp(features: string[], platform = "ios", done = true): Mock {
  const fetchMock = vi.fn(async (url: string) => {
    if (url.endsWith("/v1/info")) return json(info(features, platform))
    if (url.includes("/v1/share") || url.includes("/v1/save")) {
      return json({ done })
    }
    if (url.endsWith("/v1/insets")) {
      return json({ top: 24, right: 0, bottom: 16, left: 0 })
    }
    return json({}, 204)
  })
  vi.stubGlobal("fetch", fetchMock)
  return fetchMock
}

function callsTo(fetchMock: Mock, path: string) {
  return fetchMock.mock.calls.filter(([url]) => String(url).includes(path))
}

class FakeEventSource {
  static instances: FakeEventSource[] = []
  listeners = new Map<string, (event: { data?: string }) => void>()
  closed = false
  constructor(public url: string) {
    FakeEventSource.instances.push(this)
  }
  addEventListener(name: string, cb: (event: { data?: string }) => void) {
    this.listeners.set(name, cb)
  }
  close() {
    this.closed = true
  }
  emit(name: string, data?: string) {
    this.listeners.get(name)?.({ data })
  }
}

beforeEach(() => {
  resetNativeShellForTests()
  FakeEventSource.instances = []
  vi.stubGlobal("EventSource", FakeEventSource)
})

afterEach(() => {
  delete w.__CODEG_MOBILE__
  resetNativeShellForTests()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe("in a browser", () => {
  it("asks nothing and does nothing natively", async () => {
    const fetchMock = stubApp(["open-external", "share-file", "haptics"])
    expect(await loadNativeShellInfo()).toBeNull()
    expect(await hasNativeFeature("share-file")).toBe(false)
    expect(openExternalNatively("https://example.com/")).toBe(false)
    expect(await saveFileNatively(new Blob(["x"]), "a.txt")).toBeNull()
    nativeHaptic("light")
    await setKeepAwake(true)
    subscribeNativeEvents(() => {})
    expect(fetchMock).not.toHaveBeenCalled()
    expect(FakeEventSource.instances).toHaveLength(0)
  })
})

describe("in the mobile app", () => {
  beforeEach(() => {
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
  })

  it("asks the app once what it offers", async () => {
    const fetchMock = stubApp(["switcher", "haptics"])
    expect(nativeFeatureNow("haptics")).toBe(false)
    await Promise.all([loadNativeShellInfo(), loadNativeShellInfo()])
    expect(await hasNativeFeature("haptics")).toBe(true)
    expect(await hasNativeFeature("share-file")).toBe(false)
    expect(nativeFeatureNow("haptics")).toBe(true)
    expect(callsTo(fetchMock, "/v1/info")).toHaveLength(1)
  })

  it("asks again after the app did not answer", async () => {
    const fetchMock = vi.fn().mockRejectedValueOnce(new Error("down"))
    vi.stubGlobal("fetch", fetchMock)
    expect(await loadNativeShellInfo()).toBeNull()
    fetchMock.mockResolvedValueOnce(json(info(["haptics"])))
    expect((await loadNativeShellInfo())?.features).toEqual(["haptics"])
  })

  it("opens other sites and mail outside, but not its own pages", async () => {
    const fetchMock = stubApp(["open-external"])
    // Unknown until the app answered: the caller opens it its own way.
    expect(openExternalNatively("https://example.com/")).toBe(false)
    await loadNativeShellInfo()
    expect(openExternalNatively("https://example.com/a")).toBe(true)
    expect(openExternalNatively("mailto:a@b.c")).toBe(true)
    expect(openExternalNatively("/settings")).toBe(false)
    expect(openExternalNatively(`${window.location.origin}/x`)).toBe(false)
    expect(openExternalNatively("javascript:alert(1)")).toBe(false)
    const opened = callsTo(fetchMock, "/v1/open-external").map(
      ([, init]) => JSON.parse((init as RequestInit).body as string).url
    )
    expect(opened).toEqual(["https://example.com/a", "mailto:a@b.c"])
  })

  it("does not open outside when the app does not offer it", async () => {
    stubApp(["switcher"])
    await loadNativeShellInfo()
    expect(openExternalNatively("https://example.com/")).toBe(false)
  })

  it("saves through the share sheet on iOS", async () => {
    const fetchMock = stubApp(["share-file", "save-file"], "ios")
    const blob = new Blob(["hello"], { type: "text/plain" })
    expect(await saveFileNatively(blob, "a b.txt")).toBe("done")
    const [[url, init]] = callsTo(fetchMock, "/v1/share")
    expect(url).toBe("/__codeg_native/v1/share?name=a+b.txt&type=text%2Fplain")
    expect((init as RequestInit).method).toBe("POST")
    expect((init as RequestInit).body).toBe(blob)
  })

  it("saves through the save dialog on Android, and hears a dismissal", async () => {
    const fetchMock = stubApp(["share-file", "save-file"], "android", false)
    expect(await saveFileNatively(new Blob(["x"]), "a.bin")).toBe("dismissed")
    expect(callsTo(fetchMock, "/v1/save")).toHaveLength(1)
    expect(callsTo(fetchMock, "/v1/share")).toHaveLength(0)
  })

  it("leaves saving to the page when the app can do neither", async () => {
    stubApp(["haptics"])
    expect(await saveFileNatively(new Blob(["x"]), "a.txt")).toBeNull()
    expect(await shareFileNatively(new Blob(["x"]), "a.txt")).toBeNull()
  })

  it("says why the app could not take a file", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url.endsWith("/v1/info")
          ? json(info(["share-file"]))
          : json({ error: "no screen" }, 500)
      )
    )
    await expect(shareFileNatively(new Blob(["x"]), "a")).rejects.toThrow(
      "no screen"
    )
  })

  it("plays haptics only when offered", async () => {
    const fetchMock = stubApp(["haptics"])
    nativeHaptic("success")
    await loadNativeShellInfo()
    nativeHaptic("warning")
    const kinds = callsTo(fetchMock, "/v1/haptic").map(
      ([, init]) => JSON.parse((init as RequestInit).body as string).kind
    )
    expect(kinds).toEqual(["warning"])
  })

  it("keeps the screen on in the order asked, only when offered", async () => {
    const fetchMock = stubApp(["keep-awake"])
    // The app takes its time over the first one.
    let answer: () => void = () => {}
    const slow = new Promise<void>((resolve) => {
      answer = resolve
    })
    const base = fetchMock.getMockImplementation()!
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (init?.body === '{"on":true}') await slow
      return base(url, init)
    })
    const sent = () =>
      callsTo(fetchMock, "/v1/keep-awake").map(
        ([, init]) => JSON.parse((init as RequestInit).body as string).on
      )
    void setKeepAwake(true)
    const off = setKeepAwake(false)
    await vi.waitFor(() => expect(sent()).toEqual([true]))
    answer()
    await off
    expect(sent()).toEqual([true, false])

    resetNativeShellForTests()
    const older = stubApp(["haptics"])
    await setKeepAwake(true)
    expect(callsTo(older, "/v1/keep-awake")).toHaveLength(0)
  })

  it("does not fail when the app cannot be asked for the screen", async () => {
    const fetchMock = stubApp(["keep-awake"])
    await loadNativeShellInfo()
    fetchMock.mockRejectedValueOnce(new TypeError("Failed to fetch"))
    await expect(setKeepAwake(true)).resolves.toBeUndefined()
    await setKeepAwake(false)
    expect(callsTo(fetchMock, "/v1/keep-awake")).toHaveLength(2)
  })

  it("puts the app's insets on the page", () => {
    applyNativeInsets({ top: 24, right: -1, bottom: 16.5, left: Number.NaN })
    const style = document.documentElement.style
    expect(style.getPropertyValue("--native-safe-top")).toBe("24px")
    expect(style.getPropertyValue("--native-safe-right")).toBe("0px")
    expect(style.getPropertyValue("--native-safe-bottom")).toBe("16.5px")
    expect(style.getPropertyValue("--native-safe-left")).toBe("0px")
  })

  it("streams the app's events to every subscriber, once", async () => {
    stubApp(["events"])
    const a = vi.fn()
    const b = vi.fn()
    const offA = subscribeNativeEvents(a)
    const offB = subscribeNativeEvents(b)
    await loadNativeShellInfo()
    await Promise.resolve()
    expect(FakeEventSource.instances).toHaveLength(1)
    const source = FakeEventSource.instances[0]
    expect(source.url).toBe("/__codeg_native/v1/events")
    source.emit("resumed")
    source.emit("tunnel-ready")
    expect(a.mock.calls).toEqual([["resumed"], ["tunnel-ready"]])
    expect(b).toHaveBeenCalledTimes(2)
    offA()
    expect(source.closed).toBe(false)
    offB()
    expect(source.closed).toBe(true)
  })

  it("hands a tapped notification's conversation to its subscribers", async () => {
    stubApp(["events"])
    const open = vi.fn()
    const off = subscribeNativeOpenConversation(open)
    await loadNativeShellInfo()
    await Promise.resolve()
    expect(FakeEventSource.instances).toHaveLength(1)
    const source = FakeEventSource.instances[0]
    source.emit("open-conversation", '{"conversationId":42}')
    // Not a conversation: dropped.
    source.emit("open-conversation", '{"conversationId":"42"}')
    source.emit("open-conversation", '{"conversationId":0}')
    source.emit("open-conversation", "not json")
    source.emit("open-conversation")
    expect(open.mock.calls).toEqual([[42]])
    off()
    expect(source.closed).toBe(true)
  })

  it("keeps a tap that came before anyone listened for it, once", async () => {
    stubApp(["events"])
    // The stream is opened for another subscriber first.
    const offEvents = subscribeNativeEvents(() => {})
    await loadNativeShellInfo()
    await Promise.resolve()
    FakeEventSource.instances[0].emit(
      "open-conversation",
      '{"conversationId":7}'
    )
    const open = vi.fn()
    const off = subscribeNativeOpenConversation(open)
    expect(open.mock.calls).toEqual([[7]])
    const later = vi.fn()
    const offLater = subscribeNativeOpenConversation(later)
    expect(later).not.toHaveBeenCalled()
    // One stream for both kinds of subscriber.
    await Promise.resolve()
    expect(FakeEventSource.instances).toHaveLength(1)
    offEvents()
    off()
    offLater()
  })

  it("opens no event stream for an app that sends none", async () => {
    stubApp(["switcher"])
    subscribeNativeEvents(() => {})
    await loadNativeShellInfo()
    await Promise.resolve()
    expect(FakeEventSource.instances).toHaveLength(0)
  })

  it("hands a download link's file to the app", async () => {
    const fetchMock = stubApp(["share-file"])
    await loadNativeShellInfo()
    const onError = vi.fn()
    // jsdom has no object URLs: the browser's own, as far as needed here.
    const madeUrl = `blob:${window.location.origin}/0b6c1f9e`
    const { createObjectURL, revokeObjectURL } = URL
    URL.createObjectURL = () => madeUrl
    URL.revokeObjectURL = () => {}
    const undo = installNativeDownloads(onError)
    try {
      // As the page's own code does it: make, click, revoke.
      const blob = new Blob(["chart"], { type: "image/png" })
      const url = URL.createObjectURL(blob)
      const link = document.createElement("a")
      link.href = url
      link.download = "chart.png"
      document.body.append(link)
      const clicked = new MouseEvent("click", {
        bubbles: true,
        cancelable: true,
      })
      link.dispatchEvent(clicked)
      link.remove()
      URL.revokeObjectURL(url)
      expect(clicked.defaultPrevented).toBe(true)
      await vi.waitFor(() =>
        expect(callsTo(fetchMock, "/v1/share")).toHaveLength(1)
      )
      const [[shareUrl, init]] = callsTo(fetchMock, "/v1/share")
      expect(shareUrl).toContain("name=chart.png")
      expect((init as RequestInit).body).toBe(blob)
      expect(onError).not.toHaveBeenCalled()
    } finally {
      undo()
      URL.createObjectURL = createObjectURL
      URL.revokeObjectURL = revokeObjectURL
    }
  })

  it("leaves other sites' links alone", async () => {
    stubApp(["share-file"])
    await loadNativeShellInfo()
    const undo = installNativeDownloads(vi.fn())
    try {
      const link = document.createElement("a")
      link.href = "https://example.com/file.zip"
      link.download = "file.zip"
      document.body.append(link)
      // What the page saw, after the app's handler; then no navigation
      // (jsdom has none).
      let prevented: boolean | null = null
      link.addEventListener("click", (event) => {
        prevented = event.defaultPrevented
        event.preventDefault()
      })
      link.dispatchEvent(
        new MouseEvent("click", { bubbles: true, cancelable: true })
      )
      link.remove()
      expect(prevented).toBe(false)
    } finally {
      undo()
    }
  })

  it("asks the app for push only when it offers push", async () => {
    stubApp(["events"])
    expect(await fetchNativePush()).toBeNull()

    resetNativeShellForTests()
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith("/v1/info")) return json(info(["push"]))
      if (init?.method === "POST") {
        const { enabled } = JSON.parse(String(init.body)) as {
          enabled: boolean
        }
        return enabled
          ? json({ subscribed: true, kind: "native" })
          : json({ error: "not_reachable" }, 502)
      }
      return json({ permission: "prompt", enabled: false })
    })
    vi.stubGlobal("fetch", fetchMock)
    expect(await fetchNativePush()).toEqual({
      permission: "prompt",
      enabled: false,
    })
    expect(await setNativePush(true)).toEqual({
      subscribed: true,
      kind: "native",
    })
    const posted = callsTo(fetchMock, "/v1/push").find(
      ([, init]) => (init as RequestInit | undefined)?.method === "POST"
    )
    expect(JSON.parse(String((posted?.[1] as RequestInit).body))).toEqual({
      enabled: true,
    })
    const failure = await setNativePush(false).catch((err: unknown) => err)
    expect(failure).toBeInstanceOf(NativePushError)
    expect((failure as NativePushError).reason).toBe("not_reachable")
  })
})

describe("the way to the computer", () => {
  beforeEach(() => {
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
  })
  afterEach(() => {
    delete w.__CODEG_MOBILE__
    resetNativeShellForTests()
    vi.unstubAllGlobals()
  })

  it("asks the app for another only where it can", async () => {
    let fetchMock = stubApp(["switcher"])
    await loadNativeShellInfo()
    await reopenNativeRoute()
    expect(callsTo(fetchMock, "/v1/reconnect")).toHaveLength(0)

    resetNativeShellForTests()
    fetchMock = stubApp(["switcher", "reconnect"])
    await loadNativeShellInfo()
    await reopenNativeRoute()
    expect(callsTo(fetchMock, "/v1/reconnect")).toHaveLength(1)
    // The app gone meanwhile: the requests after it say so.
    fetchMock.mockRejectedValue(new TypeError("Failed to fetch"))
    await expect(reopenNativeRoute()).resolves.toBeUndefined()
  })

  it("tells the switcher when the computer removed the phone", async () => {
    const fetchMock = stubApp(["switcher"])
    await openNativeSwitcher()
    await openNativeSwitcher(true)
    const urls = callsTo(fetchMock, "/v1/switcher").map(([url]) => String(url))
    expect(urls[0]).toMatch(/\/switcher$/)
    expect(urls[1]).toMatch(/\/switcher\?reason=revoked$/)
  })
})
