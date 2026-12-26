import { getActiveRemoteConnectionId, getServerBaseUrl } from "@/lib/transport"

/**
 * Names the backend this window works with, inside a localStorage key.
 * Backends share a localStorage only in the desktop app's remote windows;
 * elsewhere each has its own origin. A remote one is its address: a saved
 * connection can be pointed at another server, whose conversations have the
 * same ids.
 */
export function backendStorageKey(): string {
  return getActiveRemoteConnectionId() === null
    ? "local"
    : `remote-${encodeURIComponent(getServerBaseUrl())}`
}
