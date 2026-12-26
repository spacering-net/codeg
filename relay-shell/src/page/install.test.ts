// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest"

import {
  MANIFEST_URL,
  applyHostName,
  cryptoSupported,
  isIosSafari,
  offersApp,
  offersInstall,
  type KeyGenerator,
} from "./install.ts"

const UA = {
  iphoneSafari:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
  iphoneChrome:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1",
  iphoneWebView:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148",
  ipadDesktop:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
  macSafari:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
  android:
    "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
}

describe("add to Home Screen offer", () => {
  it("shows for Safari on iPhone and iPad in a tab", () => {
    expect(isIosSafari(UA.iphoneSafari, 5)).toBe(true)
    expect(isIosSafari(UA.ipadDesktop, 5)).toBe(true)
    const tab = {
      userAgent: UA.iphoneSafari,
      maxTouchPoints: 5,
      standalone: false,
    }
    expect(offersInstall(tab)).toBe(true)
  })

  it("does not show anywhere else", () => {
    expect(isIosSafari(UA.iphoneChrome, 5)).toBe(false)
    expect(isIosSafari(UA.iphoneWebView, 5)).toBe(false)
    expect(isIosSafari(UA.macSafari, 0)).toBe(false)
    expect(isIosSafari(UA.android, 5)).toBe(false)
    // Already opened from the Home Screen.
    const app = {
      userAgent: UA.iphoneSafari,
      maxTouchPoints: 5,
      standalone: true,
    }
    expect(offersInstall(app)).toBe(false)
  })
})

describe("open in the app offer", () => {
  const platform = (userAgent: string, maxTouchPoints = 5) => ({
    userAgent,
    maxTouchPoints,
    standalone: false,
  })

  it("shows on phones and tablets, in any browser", () => {
    for (const ua of [
      UA.iphoneSafari,
      UA.iphoneChrome,
      UA.ipadDesktop,
      UA.android,
    ]) {
      expect(offersApp(platform(ua))).toBe(true)
    }
  })

  it("does not show on a computer or from the Home Screen", () => {
    expect(offersApp(platform(UA.macSafari, 0))).toBe(false)
    const app = { ...platform(UA.android), standalone: true }
    expect(offersApp(app)).toBe(false)
  })
})

describe("applyHostName", () => {
  afterEach(() => {
    document.head.replaceChildren()
    document.title = ""
  })

  function head(): { manifest: HTMLLinkElement; title: HTMLMetaElement } {
    const manifest = document.createElement("link")
    manifest.rel = "manifest"
    manifest.href = MANIFEST_URL
    const title = document.createElement("meta")
    title.name = "apple-mobile-web-app-title"
    title.content = "Codeg"
    document.head.append(manifest, title)
    return { manifest, title }
  }

  it("names the manifest, the iOS title and the tab after the computer", () => {
    const { manifest, title } = head()
    applyHostName("Studio & Co")
    const named = `${MANIFEST_URL}?name=Studio%20%26%20Co`
    expect(manifest.getAttribute("href")).toBe(named)
    expect(title.content).toBe("Studio & Co")
    expect(document.title).toBe("Studio & Co")
  })

  it("goes back to Codeg without a computer", () => {
    const { manifest, title } = head()
    applyHostName("Studio")
    applyHostName(null)
    expect(manifest.getAttribute("href")).toBe(MANIFEST_URL)
    expect(title.content).toBe("Codeg")
    expect(document.title).toBe("Codeg")
  })
})

describe("cryptoSupported", () => {
  function subtle(missing: string | null): KeyGenerator {
    return {
      generateKey: vi.fn(async (algorithm: { name: string }) => {
        if (algorithm.name === missing) throw new Error("NotSupportedError")
        return {}
      }),
    }
  }

  it("needs both X25519 and Ed25519", async () => {
    expect(await cryptoSupported(subtle(null))).toBe(true)
    expect(await cryptoSupported(subtle("X25519"))).toBe(false)
    expect(await cryptoSupported(subtle("Ed25519"))).toBe(false)
  })
})
