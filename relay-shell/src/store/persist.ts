/**
 * Asks the browser to keep this origin's storage. Without it a browser may
 * evict the device key and the pairing (Safari clears a site's storage
 * after 7 days without a visit), and the device has to pair again.
 */

/** The part of `StorageManager` used here. */
export interface PersistableStorage {
  persisted(): Promise<boolean>
  persist(): Promise<boolean>
}

function browserStorage(): PersistableStorage | undefined {
  if (typeof navigator === "undefined") return undefined
  return (navigator as { storage?: PersistableStorage }).storage
}

/**
 * Requests persistent storage unless it is granted already. Whatever the
 * browser answers is fine: nothing else depends on it.
 */
export async function ensurePersisted(
  storage: PersistableStorage | undefined = browserStorage()
): Promise<void> {
  if (
    !storage ||
    typeof storage.persisted !== "function" ||
    typeof storage.persist !== "function"
  ) {
    return
  }
  try {
    if (await storage.persisted()) return
    await storage.persist()
  } catch {
    // Not available here (some private modes); nothing to do.
  }
}
