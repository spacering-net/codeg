/**
 * This Codeg's own SpaceRing account — the desktop app's, or a
 * codeg-server's — as the account card in Settings → System and the relay
 * settings use it. Not Codeg Web's per-browser sign-in (`./web-source.ts`).
 *
 * How a sign-in comes back depends on where this page runs:
 *
 * - **desktop** — a local desktop window: the backend opens the system
 *   browser and listens on loopback (`srn_sign_in`).
 * - **browser** — a browser on a codeg-server: the server makes the login
 *   request for this page's origin, this page opens SpaceRing in a new tab,
 *   and SpaceRing sends that tab to `<origin>/srn-callback/` with the code in
 *   the fragment, which `/srn-callback/` hands to the server.
 * - **elsewhere** — reached through a relay (the account is managed only on
 *   a direct connection; the relay refuses every account route), inside the
 *   Codeg mobile app (it opens no new tab to sign in in), or a remote
 *   workspace window (the account shown would not be this computer's): no
 *   sign-in is offered.
 */
import {
  beginSrnInstanceLogin,
  reopenSrnInstanceSignIn,
  signInSrnInstanceOnDesktop,
} from "@/lib/api"
import { isRemoteDesktopWindow } from "@/lib/platform"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import { isDesktop } from "@/lib/transport"
import { isNativeShell } from "@/lib/transport/detect"
import type { CallOptions } from "@/lib/transport/types"
import type { AppCommandError } from "@/lib/types"
import { openInNewTab } from "./navigate"
import { forgetSignInOrigin, noteSignInOrigin } from "./return-to"
import { asSrnAccountState, desktopSrnAccount } from "./source"
import type { SrnAccountState } from "./types"
import { webSrnAccount } from "./web-source"

export type InstanceSignInWay = "desktop" | "browser" | "elsewhere"

export function instanceSignInWay(): InstanceSignInWay {
  // The mobile app shows no new tab to sign in in (nor over a relay may
  // the account be managed at all).
  if (isReachedThroughRelay() || isNativeShell()) return "elsewhere"
  if (isDesktop()) return isRemoteDesktopWindow() ? "elsewhere" : "desktop"
  return "browser"
}

/** The account's own refusal for a page that cannot sign in here, shaped as
 *  the backend's (`SrnAccount.errors.signInOnComputer`). */
const SIGN_IN_ON_COMPUTER: AppCommandError = {
  code: "permission_denied",
  message: "Sign in to SpaceRing on the computer this Codeg runs on",
  i18n_key: "SrnAccount.errors.signInOnComputer",
  i18n_params: { code: "sign_in_on_computer" },
}

/** Only an address a tab may be sent to: SpaceRing's page, over HTTP(S). */
function isWebAddress(url: string): boolean {
  try {
    const { protocol } = new URL(url)
    return protocol === "https:" || protocol === "http:"
  } catch {
    return false
  }
}

/**
 * Starts a sign-in. Call it straight from the click, before anything else
 * is awaited: on the web the new tab is opened inside the click (a tab
 * opened later is a pop-up a browser may block), and pointed at SpaceRing
 * once the server has made the login request. If the browser blocked the
 * tab anyway, this tab goes to SpaceRing instead and comes back to
 * `/srn-callback/`, whose "back" returns to the UI this started in
 * (`./return-to.ts`).
 *
 * Answers the account (desktop: `pending`), or `null` on the web, where the
 * account changes when the page SpaceRing sends the browser to completes the
 * sign-in (the `srn://account-changed` event says so). `options` are the
 * server call's (a typed access token confirming it, see
 * `shared-token-confirm.tsx`).
 */
export async function startInstanceSignIn(
  options?: CallOptions
): Promise<SrnAccountState | null> {
  const way = instanceSignInWay()
  if (way === "desktop") {
    return asSrnAccountState(await signInSrnInstanceOnDesktop())
  }
  if (way === "elsewhere") throw SIGN_IN_ON_COMPUTER
  const tab = window.open("about:blank", "_blank")
  noteSignInOrigin(window.location.pathname)
  try {
    const { authorizeUrl } = await beginSrnInstanceLogin(
      window.location.origin,
      options
    )
    if (!isWebAddress(authorizeUrl)) {
      throw new Error("Not an authorization page")
    }
    if (tab && !tab.closed) {
      // The page SpaceRing shows must not reach back into this one.
      tab.opener = null
      tab.location.href = authorizeUrl
    } else {
      window.location.assign(authorizeUrl)
    }
    return null
  } catch (error) {
    tab?.close()
    forgetSignInOrigin()
    throw error
  }
}

/** Opens the waiting sign-in's page again: the system browser on the
 *  desktop, a new tab on the web. */
export async function reopenInstanceSignIn(
  state: SrnAccountState
): Promise<SrnAccountState | null> {
  const way = instanceSignInWay()
  if (way === "desktop") {
    return asSrnAccountState(await reopenSrnInstanceSignIn())
  }
  if (way === "elsewhere") throw SIGN_IN_ON_COMPUTER
  if (state.status === "pending" && isWebAddress(state.authorizationUrl)) {
    openInNewTab(state.authorizationUrl)
  }
  return null
}

/** SpaceRing's console, for this account: the system browser on the
 *  desktop, a new tab on a codeg-server (so call it straight from the
 *  click). */
export function openInstanceConsole(): Promise<void> {
  const way = instanceSignInWay()
  if (way === "desktop") return desktopSrnAccount.openConsole()
  if (way === "elsewhere") return Promise.reject(SIGN_IN_ON_COMPUTER)
  return webSrnAccount.openConsole()
}
