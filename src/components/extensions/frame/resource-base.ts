/**
 * Where this window's iframe panels load their resources from (plan §8.4
 * P7b), passed to `extensions_frame_open` as `resourceBase`:
 *
 * - a browser (Web bearer or proxy auth): codeg-server's own resource route,
 *   `<server>/api/extensions/frame/`;
 * - a desktop window, local or of a remote workspace: the desktop's loopback
 *   listener (`extensions_frame_resource_base`), which fetches a remote's
 *   resources itself with the connection's credentials.
 *
 * `null` when there is none (the listener could not start, no server
 * address, a server reached by an IPv6 literal): the panel then opens
 * single-file (P7a), as before.
 */

import { frameResourceBase } from "@/lib/extensions/api"
import {
  getActiveRemoteConnectionId,
  getServerBaseUrl,
  isDesktop,
} from "@/lib/transport"

/** codeg-server's resource route under its base URL (`resources.rs`). */
export const SERVER_FRAME_RESOURCE_PATH = "/api/extensions/frame/"

export async function resolveFrameResourceBase(): Promise<string | null> {
  if (!isDesktop()) {
    const server = getServerBaseUrl().replace(/\/+$/, "")
    // A CSP source cannot name an IPv6 literal host (the backend refuses
    // such a base): single-file there.
    if (!server || isIpv6Literal(server)) return null
    return `${server}${SERVER_FRAME_RESOURCE_PATH}`
  }
  try {
    return await frameResourceBase(getActiveRemoteConnectionId())
  } catch {
    return null
  }
}

function isIpv6Literal(origin: string): boolean {
  try {
    return new URL(origin).hostname.startsWith("[")
  } catch {
    return true
  }
}
