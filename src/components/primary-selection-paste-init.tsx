"use client"

import { useEffect } from "react"
import { detectPlatform } from "@/hooks/use-platform"
import { isTauriRuntime } from "@/lib/transport/detect"
import {
  installPrimarySelectionPaste,
  readPrimarySelection,
} from "@/lib/primary-selection-paste"

/**
 * Makes a middle click in the Linux desktop app paste the PRIMARY selection
 * into the composer, terminal and code editor, as it does everywhere else on
 * that desktop — see `@/lib/primary-selection-paste`. Nothing elsewhere:
 * browsers already do this, and other desktops have no PRIMARY selection.
 */
export function PrimarySelectionPasteInit() {
  useEffect(() => {
    if (!isTauriRuntime() || detectPlatform() !== "linux") return
    return installPrimarySelectionPaste(window, readPrimarySelection)
  }, [])
  return null
}
