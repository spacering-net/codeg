/**
 * The Android System WebView floor. The computers' `/mobile` pages are
 * built on Tailwind CSS v4, which needs Chromium 111 or later; on an older
 * WebView they would open broken. Android updates the WebView through
 * Google Play, apart from the system, and a phone can lag far behind, so
 * the launcher checks first and asks for the update instead of opening
 * computers.
 *
 * This runs before anything else of the launcher, on that old engine: the
 * launcher's bundle is built for Chromium 80 syntax (Android 11, the oldest
 * the app installs on, shipped Chromium 83), and the screen below sticks to
 * DOM calls every such engine has.
 */
import { h } from "../ui/dom.ts"
import type { T } from "./i18n.ts"

/** Tailwind CSS v4's floor. */
export const MIN_CHROMIUM = 111

/** Android System WebView on Google Play (opened in the system browser,
 * which hands it to the Play Store). */
export const WEBVIEW_STORE_URL =
  "https://play.google.com/store/apps/details?id=com.google.android.webview"

/** The Chromium major version in a user agent, if it names one. */
export function chromiumMajor(userAgent: string): number | null {
  const match = /\bChrome\/(\d+)\./.exec(userAgent)
  return match ? Number(match[1]) : null
}

/**
 * The WebView's Chromium version when it is too old for the computers'
 * pages; null when it is recent enough, or not Android's (iOS has WebKit,
 * updated with the system, whose floor the app's minimum iOS covers).
 */
export function outdatedWebView(
  platform: string | undefined,
  userAgent: string
): number | null {
  if (platform !== "android") return null
  const major = chromiumMajor(userAgent)
  return major !== null && major < MIN_CHROMIUM ? major : null
}

/** The screen asking to update the WebView, in place of the launcher. */
export function renderWebViewGate(
  root: HTMLElement,
  t: T,
  version: number
): void {
  const vars = { version: String(version), required: String(MIN_CHROMIUM) }
  const update = h("a", {
    class: "btn btn-primary",
    text: t("webview.update"),
    // Leaving the app: the WebView hands links out to the system browser.
    attrs: { href: WEBVIEW_STORE_URL },
  })
  root.textContent = ""
  root.append(
    h(
      "main",
      { class: "screen" },
      h(
        "section",
        { class: "card" },
        h("h1", { class: "card-title", text: t("webview.title") }),
        h("p", { class: "card-sub", text: t("webview.body", vars) }),
        h("div", { class: "actions" }, update)
      )
    )
  )
}
