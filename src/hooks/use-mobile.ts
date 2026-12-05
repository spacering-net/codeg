"use client"

import { useMediaQuery } from "./use-media-query"

const MOBILE_BREAKPOINT = "(max-width: 767px)"

export function useIsMobile(): boolean {
  return useMediaQuery(MOBILE_BREAKPOINT)
}

/** `useIsMobile`'s answer right now, for code outside React (stores). */
export function isMobileViewport(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia(MOBILE_BREAKPOINT).matches
  )
}
