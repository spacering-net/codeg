"use client"

// The page's standing link to the Codeg mobile app around it, mounted once
// for the whole app. Outside the app it does nothing. With what the app
// offers (`lib/native-shell.ts`): a tapped push notification opens its
// conversation, downloads go to the app's share sheet or save dialog, the
// system's bars follow the page's theme, and on a phone whose WebView gives
// no safe-area insets the app's take their place.

import { useEffect, useRef } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { toErrorMessage } from "@/lib/app-error"
import {
  applyNativeInsets,
  fetchNativeInsets,
  installNativeDownloads,
  loadNativeShellInfo,
  reportNativeTheme,
  subscribeNativeEvents,
  subscribeNativeOpenConversation,
} from "@/lib/native-shell"
import {
  openConversationFromShell,
  resumeCarriedConversation,
} from "@/lib/relay/open-conversation"
import { isNativeShell } from "@/lib/transport/detect"

/** Waits this long after the last resize (a rotation) before asking again. */
const INSETS_SETTLE_MS = 150

/**
 * Reports the page's theme (the root's `dark` class, which every theme
 * setting ends in) to the app now and whenever it changes. Returns the undo.
 */
export function followThemeNatively(): () => void {
  const root = document.documentElement
  let last: boolean | null = null
  const report = () => {
    const dark = root.classList.contains("dark")
    if (dark === last) return
    last = dark
    void reportNativeTheme(dark).catch(() => {
      // The bars keep the style they had.
    })
  }
  report()
  const observer = new MutationObserver(report)
  observer.observe(root, { attributes: true, attributeFilter: ["class"] })
  return () => observer.disconnect()
}

/**
 * Puts the app's insets on the page now, after the page resized (a
 * rotation moves the bars) and when the app is back. Returns the undo.
 */
export function followInsetsNatively(): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined
  const update = () => {
    void fetchNativeInsets().then((insets) => {
      if (insets) applyNativeInsets(insets)
    })
  }
  const later = () => {
    clearTimeout(timer)
    timer = setTimeout(update, INSETS_SETTLE_MS)
  }
  update()
  window.addEventListener("resize", later)
  const off = subscribeNativeEvents((event) => {
    if (event === "resumed") update()
  })
  return () => {
    clearTimeout(timer)
    window.removeEventListener("resize", later)
    off()
  }
}

/**
 * Opens the conversation of each push notification tapped for this
 * computer, the way a tap forwarded by the relay Shell is opened; a tap the
 * home page carried over to this document first. Returns the undo.
 */
export function followNotificationTaps(): () => void {
  resumeCarriedConversation()
  return subscribeNativeOpenConversation((conversationId) => {
    void openConversationFromShell(conversationId)
  })
}

export function NativeShellBridge(): null {
  const t = useTranslations("NativeShell")
  // Read when a save fails, so a language change needs no reinstall.
  const tRef = useRef(t)
  useEffect(() => {
    tRef.current = t
  }, [t])

  useEffect(() => {
    if (!isNativeShell()) return
    let live = true
    // At once, before anything else opens the app's event stream: the app
    // hands a tap over once (one that came first is kept for this).
    const stops: (() => void)[] = [followNotificationTaps()]
    void loadNativeShellInfo().then((info) => {
      if (!live || !info) return
      const offers = (feature: string) => info.features.includes(feature)
      if (offers("share-file") || offers("save-file")) {
        stops.push(
          installNativeDownloads((err) => {
            toast.error(
              tRef.current("saveFailed", { message: toErrorMessage(err) })
            )
          })
        )
      }
      if (offers("theme")) stops.push(followThemeNatively())
      if (offers("insets")) stops.push(followInsetsNatively())
    })
    return () => {
      live = false
      for (const stop of stops) stop()
    }
  }, [])

  return null
}
