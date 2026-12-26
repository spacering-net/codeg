// Label of the Tauri window this document runs in. Read from the injected
// Tauri metadata (no IPC, no permission needed); "main" outside the desktop
// runtime and in tests.

import { isTauriRuntime } from "@/lib/transport/detect"

declare global {
  interface Window {
    __TAURI_INTERNALS__?: {
      metadata?: { currentWindow?: { label?: string } }
    }
  }
}

export function getCurrentWindowLabel(): string {
  if (!isTauriRuntime()) return "main"
  return window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label ?? "main"
}

/**
 * Whether this is the window "Set up agents" opens (`open_welcome_window`),
 * with a workspace beside it — not the main window on its first run.
 */
export function isWelcomeWindow(): boolean {
  const label = getCurrentWindowLabel()
  return label === "welcome" || label.startsWith("remote-welcome-")
}
