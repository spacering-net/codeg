"use client"

import { useState } from "react"
import { Smartphone, X } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import {
  MOBILE_UI_PATH,
  goToUi,
  looksLikePhone,
  writeUiModePref,
} from "@/lib/mobile-ui"
import { isDesktop } from "@/lib/platform"

const DISMISSED_KEY = "codeg:mobile-ui-offer-dismissed"

function shouldOffer(): boolean {
  if (typeof window === "undefined") return false
  if (isDesktop() || !looksLikePhone()) return false
  try {
    return localStorage.getItem(DISMISSED_KEY) !== "1"
  } catch {
    return true
  }
}

/**
 * On a phone that is showing the desktop workspace — a bookmark, a link, or
 * an earlier "switch to the desktop layout" — a line offering the phone UI.
 * Never a redirect (plan §2.1); dismissed for good on this device.
 */
export function MobileUiOffer() {
  const t = useTranslations("Mobile.offer")
  const [shown, setShown] = useState(shouldOffer)
  if (!shown) return null
  return (
    <div className="flex shrink-0 items-center gap-2 border-b border-border/60 bg-muted/50 px-3 py-1.5 text-xs">
      <Smartphone
        className="size-3.5 shrink-0 text-muted-foreground"
        aria-hidden
      />
      <span className="min-w-0 flex-1 truncate">{t("text")}</span>
      <Button
        size="sm"
        variant="secondary"
        className="h-7"
        onClick={() => {
          writeUiModePref("auto")
          // What the workspace's address still asks for (a link not opened
          // yet, say) goes along; the phone UI reads the same parameters.
          goToUi(MOBILE_UI_PATH + window.location.search)
        }}
      >
        {t("switch")}
      </Button>
      <button
        type="button"
        aria-label={t("dismiss")}
        className="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-muted"
        onClick={() => {
          try {
            localStorage.setItem(DISMISSED_KEY, "1")
          } catch {
            // Storage blocked: gone for this visit only.
          }
          setShown(false)
        }}
      >
        <X className="size-3.5" aria-hidden />
      </button>
    </div>
  )
}
