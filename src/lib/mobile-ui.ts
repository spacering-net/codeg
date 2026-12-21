import { isMobileUiPath } from "@/lib/mobile-ui-path"
import { isDesktop } from "@/lib/platform"
import { isNativeShell } from "@/lib/transport/detect"

export { isMobileUiPath }

/**
 * The phone UI lives at its own route, `/mobile` (one Next page with an
 * in-page stack navigator), beside the desktop workspace at `/workspace`.
 * Which of the two a visit lands on is decided here, once, by the entry
 * points that used to hard-code `/workspace`.
 */
export const MOBILE_UI_PATH = "/mobile"
export const DESKTOP_UI_PATH = "/workspace"

/** "auto" follows the device; the other two are the person's explicit pick. */
export type UiModePref = "auto" | "mobile" | "desktop"

export const UI_MODE_STORAGE_KEY = "codeg:ui-mode"

export function readUiModePref(): UiModePref {
  if (typeof window === "undefined") return "auto"
  try {
    const raw = localStorage.getItem(UI_MODE_STORAGE_KEY)
    return raw === "mobile" || raw === "desktop" ? raw : "auto"
  } catch {
    return "auto"
  }
}

export function writeUiModePref(pref: UiModePref): void {
  if (typeof window === "undefined") return
  try {
    if (pref === "auto") localStorage.removeItem(UI_MODE_STORAGE_KEY)
    else localStorage.setItem(UI_MODE_STORAGE_KEY, pref)
  } catch {
    // Storage full or blocked: the pick lasts for this visit only.
  }
}

/**
 * A phone app showing this page: the Codeg app (`isNativeShell`), or the
 * earlier native apps, which announce themselves as `__codegShell`.
 */
export function isMobileShell(): boolean {
  return (
    typeof window !== "undefined" &&
    (isNativeShell() ||
      (window as unknown as { __codegShell?: unknown }).__codegShell != null)
  )
}

/**
 * Whether this visit should get the phone UI. The Tauri app (a local or a
 * remote-workspace window) never does; a phone app always does, whatever
 * was picked (it has no way back from the desktop UI); a
 * browser does when the person said so, or — left on "auto" — when it is a
 * touch device, phone or tablet: `/mobile` lays itself out for the width it
 * gets. A desktop or laptop with a mouse keeps the desktop layout at any
 * width.
 */
export function prefersMobileUi(): boolean {
  if (typeof window === "undefined") return false
  if (isDesktop()) return false
  if (isMobileShell()) return true
  const pref = readUiModePref()
  if (pref !== "auto") return pref === "mobile"
  return looksLikeTouchDevice()
}

/**
 * A phone or a tablet — what "auto" sends to the phone UI. A coarse primary
 * pointer, or an iPad: iPadOS says it is a Mac, one with a touch screen, and
 * with a trackpad attached its primary pointer turns fine.
 */
export function looksLikeTouchDevice(): boolean {
  if (typeof window === "undefined") return false
  if (
    typeof window.matchMedia === "function" &&
    window.matchMedia("(pointer: coarse)").matches
  ) {
    return true
  }
  if (typeof navigator === "undefined") return false
  const ua = navigator.userAgent
  return (
    /iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1)
  )
}

/** Where a visit with no particular destination should land. */
export function homeRoute(): string {
  return prefersMobileUi() ? MOBILE_UI_PATH : DESKTOP_UI_PATH
}

/**
 * `href` (an address on `/workspace`, query and all) moved onto this visit's
 * home: the same query on `/mobile` when the phone UI is the one to show. The
 * phone UI reads the workspace's parameters (`folderId`/`conversationId`,
 * `harness`, `pa`, `srn`) itself, so every producer of such an address
 * keeps its query and only the path follows the device.
 */
export function onHomeRoute(href: string): string {
  if (!href.startsWith(DESKTOP_UI_PATH)) return href
  const rest = href.slice(DESKTOP_UI_PATH.length)
  if (rest !== "" && !/^[/?#]/.test(rest)) return href
  return homeRoute() + rest.replace(/^\/+(?=[?#]|$)/, "")
}

/**
 * Go to `href` in place of this page. Into the phone UI by a full load (see
 * `goToUi`); anywhere else with the router's `replace`, as the entry pages
 * always have.
 */
export function replaceInto(
  href: string,
  routerReplace: (href: string) => void
): void {
  if (isMobileUiPath(href.split(/[?#]/)[0])) window.location.replace(href)
  else routerReplace(href)
}

/**
 * Moves between the two UIs with a full page load, never a client-side
 * navigation: the tab store is a singleton whose sync mode is fixed when the
 * page loads, and carrying it across would let the phone's device-local tabs
 * overwrite every client's open tabs (plan §1.1).
 */
export function goToUi(path: string): void {
  window.location.assign(path)
}
