"use client"

import { useEffect } from "react"
import { installSecureInputGuard } from "@/lib/secure-input-guard"

/**
 * Installs document/window listeners that blur a focused
 * `<input type="password">` on page hide and form submission, so macOS
 * WKWebView does not keep stale `EnableSecureEventInput` / Roman-only IME
 * state after a submit disables or hides the field.
 */
export function SecureInputGuardInit() {
  useEffect(() => installSecureInputGuard(), [])
  return null
}
