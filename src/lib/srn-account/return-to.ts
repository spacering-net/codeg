/**
 * Where `/srn-callback/` leads back to once a codeg-server sign-in is done:
 * the page that started it. Settings → System by default; the phone UI's
 * settings tab when the sign-in started there. SpaceRing's page opens in a
 * new tab, which cannot read the starting tab's `sessionStorage`, so the
 * note goes into this origin's `localStorage` — and is taken off once the
 * callback page's "back" uses it.
 */
import { MOBILE_UI_PATH } from "@/lib/mobile-ui"
import { isMobileUiPath } from "@/lib/mobile-ui-path"

/** Where the account card heads Settings → System. */
export const SRN_ACCOUNT_SETTINGS_PATH = "/settings/system"

/** The phone UI's settings tab, whose top card is the account. */
export const SRN_ACCOUNT_MOBILE_PATH = `${MOBILE_UI_PATH}?tab=settings`

/** `localStorage`: `"mobile"` while a sign-in started in the phone UI. */
export const SRN_SIGN_IN_FROM_KEY = "codeg:srn-sign-in-from"

/** Notes which UI the sign-in starting now came from (`pathname`: this
 *  page's); a sign-in from anywhere else clears an older note. */
export function noteSignInOrigin(pathname: string): void {
  try {
    if (isMobileUiPath(pathname)) {
      window.localStorage.setItem(SRN_SIGN_IN_FROM_KEY, "mobile")
    } else {
      window.localStorage.removeItem(SRN_SIGN_IN_FROM_KEY)
    }
  } catch {
    // Storage blocked: "back" goes to Settings → System.
  }
}

/** Takes the note off a sign-in that never reached SpaceRing (the login
 *  request failed): an older callback page still open must not lead back
 *  to the UI of a sign-in that did not happen. */
export function forgetSignInOrigin(): void {
  try {
    window.localStorage.removeItem(SRN_SIGN_IN_FROM_KEY)
  } catch {
    // Storage blocked: nothing was noted.
  }
}

/** Where "back" leads after a sign-in, taking the note off. */
export function takeSignInReturnPath(): string {
  try {
    const from = window.localStorage.getItem(SRN_SIGN_IN_FROM_KEY)
    window.localStorage.removeItem(SRN_SIGN_IN_FROM_KEY)
    if (from === "mobile") return SRN_ACCOUNT_MOBILE_PATH
  } catch {
    // Storage blocked: nothing was noted.
  }
  return SRN_ACCOUNT_SETTINGS_PATH
}
