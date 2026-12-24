import { setKeepAwake } from "@/lib/native-shell"

/** Recordings under way: one may still take its last word when the next
 *  begins. */
let holders = 0
let lock: WakeLockSentinel | null = null

async function requestLock(): Promise<void> {
  try {
    const next = await navigator.wakeLock?.request("screen")
    if (!next) return
    if (holders === 0 || (lock && !lock.released)) await next.release()
    else lock = next
  } catch {
    // Refused (battery saver, page hidden): the screen may go dark, then.
  }
}

/** Browser and app both let the screen go when the page is hidden. */
function onVisibility(): void {
  if (document.visibilityState !== "visible") return
  void setKeepAwake(true)
  void requestLock()
}

/** Keeps the screen on, until the returned function is called. */
export function holdAwake(): () => void {
  if (++holders === 1) {
    void setKeepAwake(true)
    void requestLock()
    document.addEventListener("visibilitychange", onVisibility)
  }
  let held = true
  return () => {
    if (!held) return
    held = false
    if (--holders > 0) return
    void setKeepAwake(false)
    document.removeEventListener("visibilitychange", onVisibility)
    void lock?.release().catch(() => {})
    lock = null
  }
}
