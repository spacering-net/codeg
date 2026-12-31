import { isLoopbackHost } from "@/lib/browser/browser-url"
import { isDesktop } from "@/lib/platform"
import { getActiveRemoteConnectionId } from "@/lib/transport"
import { isNativeShell } from "@/lib/transport/detect"

/** Whether this page is on the computer Codeg runs on: only its browser can
 *  finish a sign-in that comes back to that computer. */
export function isOnCodegsComputer(): boolean {
  if (isDesktop()) return getActiveRemoteConnectionId() === null
  // The phone's app shows the page through a proxy of its own on the phone.
  if (isNativeShell()) return false
  return isLoopbackHost(window.location.hostname)
}
