"use client"

import { Loader2 } from "lucide-react"

import { CodegMark } from "./codeg-mark"

/** The launcher's font, whatever the page's own is. */
const BOOT_FONT =
  'ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif'

/**
 * What a page shows until it can draw itself. In the mobile app it is the
 * app's own first screen going on: the same icon and name in the same place as
 * the launcher and its enter page have them (`relay-shell/static/native`,
 * `codeg-mobile-core`'s `proxy/native.rs`), so that opening a computer looks
 * like one screen. The static page is drawn before any script of ours knows
 * where it is, so the choice is CSS (`data-native-shell`, set before the
 * first paint by the appearance script).
 */
export function AppBootLoading() {
  return (
    <>
      <div className="flex min-h-screen items-center justify-center bg-background text-foreground in-data-native-shell:hidden">
        <div className="flex items-center gap-3 px-2 py-1">
          <Loader2 className="h-4 w-4 animate-spin text-primary" />
          <span className="text-sm font-medium tracking-tight">codeg</span>
        </div>
      </div>
      <div className="fixed inset-0 hidden bg-background in-data-native-shell:block">
        <CodegMark className="absolute top-[38%] left-1/2 size-[76px] -translate-x-1/2" />
        <p
          className="absolute inset-x-0 top-[calc(38%+90px)] text-center text-[20px] leading-[28px] font-semibold"
          style={{ fontFamily: BOOT_FONT }}
        >
          Codeg
        </p>
      </div>
    </>
  )
}
