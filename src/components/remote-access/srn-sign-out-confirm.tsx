"use client"

/**
 * Signing this computer's SpaceRing account out also cuts SpaceRing's hosted
 * relay: every device connected through it drops, and none gets back until
 * someone signs in again. While SpaceRing's relay is on, the sign-out asks
 * first, in a dialog on the page; otherwise it just happens.
 *
 * Used by the account card in Settings and by the status bar's SRN entry on
 * the desktop (Codeg Web's entry there is the browser's own sign-in, which
 * the relay does not use).
 */

import { useCallback, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { srnLinkOf } from "@/components/settings/remote-access/relay-text"
import { getLocalRelayStatus } from "@/lib/remote-access/api"

/** Whether SpaceRing's relay is switched on for this computer. A status
 *  that cannot be read (no relay access here) asks nothing. */
export async function srnRelayOnHere(): Promise<boolean> {
  try {
    return srnLinkOf(await getLocalRelayStatus())?.enabled ?? false
  } catch {
    return false
  }
}

export interface SrnSignOutConfirm {
  /**
   * Runs `signOut` at once while SpaceRing's relay is off; otherwise calls
   * `beforeAsk` (to close a menu the dialog would sit on) and asks, running
   * `signOut` only once confirmed.
   */
  request: (signOut: () => void, beforeAsk?: () => void) => void
  /** The dialog; render it once, outside any menu. */
  dialog: ReactNode
}

export function useSrnSignOutConfirm(): SrnSignOutConfirm {
  const t = useTranslations("RemoteAccess.srnSignOut")
  const [open, setOpen] = useState(false)
  const pendingRef = useRef<(() => void) | null>(null)

  const request = useCallback((signOut: () => void, beforeAsk?: () => void) => {
    void srnRelayOnHere().then((on) => {
      if (!on) {
        signOut()
        return
      }
      beforeAsk?.()
      pendingRef.current = signOut
      setOpen(true)
    })
  }, [])

  const handleOpenChange = (next: boolean) => {
    setOpen(next)
    if (!next) pendingRef.current = null
  }

  const confirm = () => {
    const signOut = pendingRef.current
    pendingRef.current = null
    setOpen(false)
    signOut?.()
  }

  const dialog = (
    <AlertDialog open={open} onOpenChange={handleOpenChange}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("title")}</AlertDialogTitle>
          <AlertDialogDescription>{t("description")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={confirm}>
            {t("confirm")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )

  return { request, dialog }
}
