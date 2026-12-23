"use client"

import { useEffect } from "react"
import { ShieldAlert } from "lucide-react"
import { useTranslations } from "next-intl"
import {
  AlertDialog,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogMedia,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import { useWebLink } from "@/hooks/use-web-link"
import { openNativeSwitcher } from "@/lib/native-shell"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import { isNativeShell } from "@/lib/transport/detect"
import { redirectToCodegLogin } from "@/lib/transport/web-auth"
import { nudgeWebLink } from "@/lib/transport/web-connection-store"

import { ConnectionNotice } from "./connection-notice"

/**
 * Global, single-instance guard mounted once at the root layout: everything
 * the app says about its link to the server comes from here, whatever page
 * is open. A link that is down is told by a small floating notice
 * (`ConnectionNotice`), which leaves the page usable; a dialog comes only
 * for what the person has to settle — an expired session, a proxy's sign-in,
 * a phone the computer no longer takes. Inert outside web mode — the store
 * says "connected" for SSR / desktop / remote-desktop.
 */
export function WebConnectionGuard() {
  // The browser says at once when the network changes or the tab is looked
  // at again after sleep: the link is checked then rather than when the next
  // attempt is due (seconds away) or never (one that died quietly).
  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState === "visible") nudgeWebLink()
    }
    window.addEventListener("online", nudgeWebLink)
    window.addEventListener("offline", nudgeWebLink)
    document.addEventListener("visibilitychange", onVisible)
    return () => {
      window.removeEventListener("online", nudgeWebLink)
      window.removeEventListener("offline", nudgeWebLink)
      document.removeEventListener("visibilitychange", onVisible)
    }
  }, [])

  return (
    <>
      <ConnectionNotice />
      <RefusalDialog />
    </>
  )
}

function RefusalDialog() {
  const t = useTranslations("WebConnection")
  const { state } = useWebLink()
  const showUnauthorized = state === "unauthorized"
  // A proxy in front of Codeg (e.g. Cloudflare Access) rejected the request:
  // its session expired, not the Codeg token. A top-level reload lets the
  // proxy run its own login flow and keeps the token; "Go to login" stays as
  // the way out should the proxy keep refusing after the reload.
  const showProxyUnauthorized = state === "proxyUnauthorized"
  if (!showUnauthorized && !showProxyUnauthorized) return null

  // The mobile app signs the page in itself: Codeg's own refusal means the
  // computer no longer takes this phone.
  const native = isNativeShell()
  const removed = native && showUnauthorized
  // Inside the relay Shell there is no login page either: the Host's bridge
  // signs every request in for this device. A refusal there is the Host
  // turning the device away, which only reloading (or pairing again) can
  // answer.
  const relayRefused = !removed && (native || isReachedThroughRelay())

  const [title, description] = removed
    ? [t("phoneRemovedTitle"), t("phoneRemovedDescription")]
    : relayRefused
      ? [t("relayRefusedTitle"), t("relayRefusedDescription")]
      : showProxyUnauthorized
        ? [t("proxySignInTitle"), t("proxySignInDescription")]
        : [t("sessionExpiredTitle"), t("sessionExpiredDescription")]
  const reload = (
    <Button onClick={() => window.location.reload()}>{t("reloadPage")}</Button>
  )

  return (
    <AlertDialog open onOpenChange={() => {}}>
      <AlertDialogContent
        // Forced state: block Esc/outside dismissal. Nothing on the page
        // works until it is settled.
        onEscapeKeyDown={(e) => e.preventDefault()}
      >
        <AlertDialogHeader>
          <AlertDialogMedia>
            <ShieldAlert className="text-destructive" />
          </AlertDialogMedia>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          {native ? (
            <Button variant="outline" onClick={() => void openNativeSwitcher()}>
              {t("switchComputer")}
            </Button>
          ) : null}
          {removed ? (
            <Button onClick={() => void openNativeSwitcher(true)}>
              {t("addAgain")}
            </Button>
          ) : relayRefused ? (
            reload
          ) : (
            <>
              <Button
                variant={showProxyUnauthorized ? "outline" : "default"}
                onClick={() => redirectToCodegLogin()}
              >
                {t("goToLogin")}
              </Button>
              {showProxyUnauthorized ? reload : null}
            </>
          )}
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
