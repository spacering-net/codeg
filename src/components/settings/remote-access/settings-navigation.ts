"use client"

import { useCallback } from "react"
import { useRouter } from "next/navigation"

import { SETTINGS_CATALOG } from "@/components/settings/settings-catalog"
import { openInMobileSettings } from "@/lib/mobile-settings-opener"

/** Where the SpaceRing account is managed: its card heads Settings →
 *  System. */
export const SRN_ACCOUNT_SETTINGS_HREF = "/settings/system"

function isWindowsRuntime(): boolean {
  if (typeof navigator === "undefined") return false
  const platform = navigator.platform.toLowerCase()
  const userAgent = navigator.userAgent.toLowerCase()
  return platform.includes("win") || userAgent.includes("windows")
}

/** The Settings page `href` names (`/settings/<id>`), as the catalog's id;
 *  `null` for a path that is not one. */
function settingsSectionOf(href: string): string | null {
  const path = href.split(/[?#]/, 1)[0].replace(/\/+$/, "")
  return SETTINGS_CATALOG.find((entry) => entry.href === path)?.id ?? null
}

/**
 * Goes to another page of the Settings window the way its nav does: the
 * query string (a remote workspace's `?remoteConnectionId=`) carries over,
 * and Windows takes a full load (as `settings-shell.tsx` does).
 *
 * In the phone UI the page is a screen of its Settings tab instead
 * (`openInMobileSettings`), pushed onto the tab's own history: `/mobile`'s
 * query is its navigation state, not something to carry to `/settings`.
 */
export function useSettingsNavigate(): (href: string) => void {
  const router = useRouter()
  return useCallback(
    (href: string) => {
      if (typeof window === "undefined") return
      if (openInMobileSettings({ section: settingsSectionOf(href) })) return
      const search = window.location.search
      const target = search ? `${href}${search}` : href
      if (isWindowsRuntime()) {
        window.location.assign(target)
        return
      }
      router.push(target)
    },
    [router]
  )
}
