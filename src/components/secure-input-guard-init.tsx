"use client"

import { useEffect } from "react"
import { installSecureInputGuard } from "@/lib/secure-input-guard"

/**
 * Installs document/window listeners that blur focused `<input type="password">`
 * elements before window blur, page hide, tab visibility loss, or form
 * submission, preventing macOS WKWebView from retaining stale
 * `EnableSecureEventInput` / Roman-only IME state.
 */
export function SecureInputGuardInit() {
  useEffect(() => installSecureInputGuard(), [])
  return null
}
