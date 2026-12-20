// What this page asks of the Codeg mobile app when it runs inside it
// (`isNativeShell`). The app answers its own paths on the page's origin
// (`/__codeg_native/…`, `codeg-mobile-core`'s `proxy/native.rs`); there is
// no IPC.

import { useEffect, useState } from "react"

import { isNativeShell } from "@/lib/transport/detect"

const INFO_PATH = "/__codeg_native/v1/info"
const SWITCHER_PATH = "/__codeg_native/v1/switcher"

export interface NativeShellInfo {
  contract: number
  app: { version: string; platform: string }
  host: { id: string; name: string }
  route?: "direct" | "relay"
  features: string[]
}

/** Shows the app's list of computers (leaving this page). */
export async function openNativeSwitcher(): Promise<void> {
  await fetch(SWITCHER_PATH, { method: "POST", credentials: "same-origin" })
}

async function fetchNativeShellInfo(): Promise<NativeShellInfo | null> {
  try {
    const res = await fetch(INFO_PATH, { credentials: "same-origin" })
    return res.ok ? ((await res.json()) as NativeShellInfo) : null
  } catch {
    return null
  }
}

/**
 * The app's description of this page's computer, once known; null outside
 * the app (or if the app does not answer).
 */
export function useNativeShellInfo(): NativeShellInfo | null {
  const [info, setInfo] = useState<NativeShellInfo | null>(null)
  useEffect(() => {
    if (!isNativeShell()) return
    let live = true
    void fetchNativeShellInfo().then((next) => {
      if (live) setInfo(next)
    })
    return () => {
      live = false
    }
  }, [])
  return info
}
