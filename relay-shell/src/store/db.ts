/**
 * Small key-value layer over one IndexedDB database, shared by the Shell
 * page and its service worker. The page keeps its pairing here: the Host
 * record with its device token, and the device's Noise private key as raw
 * bytes (`store/devices.ts`). Both are readable by any script running on
 * this origin, like a direct-access token kept by a browser; nothing else
 * the Shell has is more secret.
 *
 * When IndexedDB is missing (Node tests) or cannot be opened (some private
 * browsing modes) an in-memory backend takes over, so pairing still works for
 * the lifetime of the page; `isStoragePersistent()` tells the UI, which
 * warns that a reload loses the pairing.
 */

export const DB_NAME = "codeg-relay"
export const DB_VERSION = 1

/** Object stores of `DB_NAME` (out-of-line keys). */
export type StoreName = "host" | "keys" | "meta"

const STORE_NAMES: readonly StoreName[] = ["host", "keys", "meta"]

export interface KvBackend {
  readonly persistent: boolean
  get<T>(store: StoreName, key: string): Promise<T | undefined>
  put(store: StoreName, key: string, value: unknown): Promise<void>
  delete(store: StoreName, key: string): Promise<void>
  /**
   * Stores `value` unless the key already holds something; resolves with
   * whatever is stored afterwards. Atomic across tabs (one transaction).
   */
  putIfAbsent<T>(store: StoreName, key: string, value: T): Promise<T>
  /**
   * Reads the value and writes `change(current)` in one transaction (atomic
   * across tabs); `undefined` from `change` leaves the value as it is and
   * `null` deletes it. `change` must be synchronous.
   */
  update(
    store: StoreName,
    key: string,
    change: (current: unknown) => unknown
  ): Promise<void>
}

export function createMemoryBackend(): KvBackend {
  const stores = new Map<StoreName, Map<string, unknown>>()
  const storeOf = (name: StoreName): Map<string, unknown> => {
    let s = stores.get(name)
    if (!s) {
      s = new Map()
      stores.set(name, s)
    }
    return s
  }
  return {
    persistent: false,
    async get<T>(store: StoreName, key: string) {
      return storeOf(store).get(key) as T | undefined
    },
    async put(store, key, value) {
      storeOf(store).set(key, value)
    },
    async delete(store, key) {
      storeOf(store).delete(key)
    },
    async putIfAbsent<T>(store: StoreName, key: string, value: T) {
      const s = storeOf(store)
      if (s.has(key)) return s.get(key) as T
      s.set(key, value)
      return value
    },
    async update(store, key, change) {
      const s = storeOf(store)
      const next = change(s.get(key))
      if (next === null) s.delete(key)
      else if (next !== undefined) s.set(key, next)
    },
  }
}

function requestResult<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error ?? new Error("IndexedDB request"))
  })
}

function transactionDone(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve()
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB aborted"))
    tx.onerror = () => reject(tx.error ?? new Error("IndexedDB error"))
  })
}

function openDatabase(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, DB_VERSION)
    req.onupgradeneeded = () => {
      const db = req.result
      for (const name of STORE_NAMES) {
        if (!db.objectStoreNames.contains(name)) db.createObjectStore(name)
      }
    }
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error ?? new Error("IndexedDB open"))
  })
}

function createIndexedDbBackend(db: IDBDatabase): KvBackend {
  // A newer version opened elsewhere (a future Shell in another tab) must
  // not be blocked by this connection.
  db.onversionchange = () => db.close()
  return {
    persistent: true,
    async get<T>(store: StoreName, key: string) {
      const os = db.transaction(store, "readonly").objectStore(store)
      const value: unknown = await requestResult(os.get(key))
      return value as T | undefined
    },
    async put(store, key, value) {
      const tx = db.transaction(store, "readwrite")
      tx.objectStore(store).put(value, key)
      await transactionDone(tx)
    },
    async delete(store, key) {
      const tx = db.transaction(store, "readwrite")
      tx.objectStore(store).delete(key)
      await transactionDone(tx)
    },
    async putIfAbsent<T>(store: StoreName, key: string, value: T) {
      const tx = db.transaction(store, "readwrite")
      const os = tx.objectStore(store)
      let stored: T = value
      const req = os.get(key)
      // Issue the write from the request callback so it stays inside the
      // same transaction (awaiting here would let it auto-commit).
      req.onsuccess = () => {
        if (req.result !== undefined) stored = req.result as T
        else os.add(value, key)
      }
      await transactionDone(tx)
      return stored
    },
    async update(store, key, change) {
      const tx = db.transaction(store, "readwrite")
      const os = tx.objectStore(store)
      const req = os.get(key)
      let failure: unknown = null
      // As in `putIfAbsent`: the write is issued from the callback so it
      // stays inside the transaction.
      req.onsuccess = () => {
        try {
          const next = change(req.result)
          if (next === null) os.delete(key)
          else if (next !== undefined) os.put(next, key)
        } catch (e) {
          failure = e
          tx.abort()
        }
      }
      try {
        await transactionDone(tx)
      } catch (e) {
        throw failure ?? e
      }
    },
  }
}

let backendPromise: Promise<KvBackend> | null = null

/** The backend in use: IndexedDB when it opens, else memory. */
export function kvBackend(): Promise<KvBackend> {
  if (!backendPromise) {
    backendPromise = (async () => {
      if (typeof indexedDB === "undefined") return createMemoryBackend()
      try {
        return createIndexedDbBackend(await openDatabase())
      } catch {
        return createMemoryBackend()
      }
    })()
  }
  return backendPromise
}

/** Replaces the backend (tests); `null` goes back to auto-detection. */
export function setKvBackend(backend: KvBackend | null): void {
  backendPromise = backend ? Promise.resolve(backend) : null
}

/** False when pairings only live as long as this page (memory fallback). */
export async function isStoragePersistent(): Promise<boolean> {
  return (await kvBackend()).persistent
}
