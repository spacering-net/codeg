import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { WebLink } from "@/lib/transport/web-transport"

const UP: WebLink = {
  state: "connected",
  everReady: true,
  opening: false,
  trying: false,
  reason: null,
}

// Controllable stand-in for the connection store. `vi.hoisted` guarantees the
// shared object exists before the hoisted `vi.mock` factory runs.
const store = vi.hoisted(() => {
  let link: unknown = null
  const listeners = new Set<() => void>()
  return {
    get: () => link,
    set: (next: unknown) => {
      link = next
      for (const listener of listeners) listener()
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    retry: vi.fn(),
    nudge: vi.fn(),
    login: vi.fn(),
    switcher: vi.fn(async () => {}),
    native: false,
  }
})

vi.mock("@/lib/transport/web-connection-store", () => ({
  subscribeWebConnection: store.subscribe,
  getWebLinkSnapshot: store.get,
  getWebLinkServerSnapshot: store.get,
  retryWebLink: store.retry,
  nudgeWebLink: store.nudge,
}))
vi.mock("@/lib/transport/web-auth", () => ({
  redirectToCodegLogin: store.login,
}))
vi.mock("@/lib/transport/detect", () => ({
  isNativeShell: () => store.native,
}))
vi.mock("@/lib/relay/embedded", () => ({ isReachedThroughRelay: () => false }))
vi.mock("@/lib/native-shell", () => ({
  openNativeSwitcher: store.switcher,
  useNativeShellInfo: () =>
    store.native ? { host: { id: "h1", name: "Mac" } } : null,
}))

import { WebConnectionGuard } from "./web-connection-guard"
import enMessages from "@/i18n/messages/en.json"

const M = enMessages.WebConnection

function renderGuard() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <WebConnectionGuard />
    </NextIntlClientProvider>
  )
}

const change = (patch: Partial<WebLink>) =>
  act(() => store.set({ ...(store.get() as WebLink), ...patch }))
const wait = (ms: number) =>
  act(() => {
    vi.advanceTimersByTime(ms)
  })
const notice = () => screen.queryByRole("status")

beforeEach(() => {
  vi.useFakeTimers()
  store.native = false
  store.set(UP)
  for (const fn of [store.retry, store.nudge, store.login, store.switcher]) {
    fn.mockClear()
  }
})
afterEach(() => {
  vi.restoreAllMocks()
  vi.useRealTimers()
})

describe("the notice of a lost connection", () => {
  it("says nothing while connected, nor of a short drop", () => {
    const { container } = renderGuard()
    expect(container.firstChild).toBeNull()
    change({ state: "reconnecting" })
    wait(3_500)
    expect(notice()).toBeNull()
    change({ state: "connected" })
    wait(20_000)
    expect(notice()).toBeNull()
  })

  it("floats instead of a dialog, and goes without a word", () => {
    renderGuard()
    change({ state: "reconnecting" })
    wait(4_250)
    expect(notice()).toHaveTextContent(M.reconnecting)
    expect(screen.queryByRole("alertdialog")).toBeNull()
    expect(screen.queryByRole("button")).toBeNull()
    const room = () =>
      document.documentElement.style.getPropertyValue(
        "--connection-notice-room"
      )
    expect(room()).not.toBe("")
    change({ state: "connected" })
    expect(notice()).toBeNull()
    expect(room()).toBe("")
  })

  it("then says what is wrong, and tries again on request", () => {
    renderGuard()
    change({ state: "reconnecting" })
    wait(15_250)
    expect(notice()).toHaveTextContent(M.serverUnreachable)
    // Only the app has other computers to go to.
    expect(screen.queryByRole("button", { name: M.switchComputer })).toBeNull()
    store.retry.mockImplementationOnce(() =>
      store.set({ ...(store.get() as WebLink), trying: true })
    )
    fireEvent.click(screen.getByRole("button", { name: M.retry }))
    expect(store.retry).toHaveBeenCalledTimes(1)
    expect(screen.getByRole("button", { name: M.retrying })).toBeDisabled()
    change({ trying: false })
    expect(screen.getByRole("button", { name: M.retry })).toBeEnabled()
  })

  it("names the computer in the app, and offers another", () => {
    store.native = true
    renderGuard()
    change({ state: "reconnecting", reason: "host_offline" })
    wait(15_250)
    expect(notice()).toHaveTextContent("Mac is offline")
    change({ reason: "unreachable" })
    expect(notice()).toHaveTextContent("Can't reach Mac")
    fireEvent.click(screen.getByRole("button", { name: M.switchComputer }))
    expect(store.switcher).toHaveBeenCalledTimes(1)
  })

  it("says that the app is connecting to a computer it opened", () => {
    store.native = true
    store.set({ ...UP, everReady: false, opening: true, trying: true })
    renderGuard()
    wait(750)
    expect(notice()).toBeNull()
    wait(500)
    expect(notice()).toHaveTextContent(M.connecting)
    // A browser's page came from the server: nothing to say yet.
  })

  it("says that the device is offline, with nothing to press", () => {
    vi.spyOn(navigator, "onLine", "get").mockReturnValue(false)
    renderGuard()
    change({ state: "reconnecting" })
    wait(2_250)
    expect(notice()).toHaveTextContent(M.deviceOffline)
    wait(20_000)
    expect(notice()).toHaveTextContent(M.deviceOffline)
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("stands over the composer on screen", () => {
    const dock = document.createElement("div")
    dock.setAttribute("data-bottom-dock", "")
    document.body.append(dock)
    vi.spyOn(dock, "getBoundingClientRect").mockReturnValue(
      new DOMRect(200, window.innerHeight - 80, 400, 80)
    )
    try {
      renderGuard()
      change({ state: "reconnecting" })
      wait(4_250)
      const box = notice()!.parentElement!
      expect(box.style.left).toBe("400px")
      expect(box.style.bottom).toBe("90px")
      expect(box.className).toContain("fixed")
    } finally {
      dock.remove()
    }
  })
})

describe("a refusal", () => {
  it("shows the session-expired dialog immediately", () => {
    renderGuard()
    change({ state: "unauthorized" })
    expect(screen.getByText(M.sessionExpiredTitle)).toBeInTheDocument()
    expect(notice()).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: M.goToLogin }))
    expect(store.login).toHaveBeenCalledTimes(1)
  })

  it("offers a reload, and still the login, when the proxy's sign-in expired", () => {
    const reload = vi.fn()
    vi.stubGlobal("location", { ...window.location, reload })
    renderGuard()
    change({ state: "proxyUnauthorized" })
    expect(screen.getByText(M.proxySignInTitle)).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: M.reloadPage }))
    expect(reload).toHaveBeenCalledTimes(1)
    expect(store.login).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole("button", { name: M.goToLogin }))
    expect(store.login).toHaveBeenCalledTimes(1)
    vi.unstubAllGlobals()
  })

  it("offers to add the computer again when it removed the phone", () => {
    store.native = true
    renderGuard()
    change({ state: "unauthorized", reason: "revoked" })
    expect(screen.getByText(M.phoneRemovedTitle)).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: M.goToLogin })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: M.addAgain }))
    expect(store.switcher).toHaveBeenLastCalledWith(true)
    fireEvent.click(screen.getByRole("button", { name: M.switchComputer }))
    expect(store.switcher).toHaveBeenLastCalledWith()
  })
})

describe("what the browser knows of the network", () => {
  it("has the link checked at once", () => {
    renderGuard()
    window.dispatchEvent(new Event("online"))
    window.dispatchEvent(new Event("offline"))
    document.dispatchEvent(new Event("visibilitychange"))
    expect(store.nudge).toHaveBeenCalledTimes(3)
  })
})
