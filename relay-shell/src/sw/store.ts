/**
 * The worker's persistent state in IndexedDB: the owner, the client bindings
 * and the current Host build. A browser may stop an idle worker at any time;
 * the next event starts a fresh one that must route exactly as the old one
 * would have, so it reads this before routing anything.
 *
 * A database of its own (not the page's `codeg-relay`), so the two never
 * have to agree on schema versions.
 */
import type { Owner } from "./owner.ts"

const DB_NAME = "codeg-relay-sw"
const DB_VERSION = 1
const STORE = "state"
const KEY = "state"

export interface PersistedState {
  owner: Owner | null
  lastGen: number
  bindings: Record<string, number>
  buildId: string | null
}

export function emptyPersistedState(): PersistedState {
  return { owner: null, lastGen: 0, bindings: {}, buildId: null }
}

function isOwner(value: unknown): value is Owner {
  if (typeof value !== "object" || value === null) return false
  const o = value as Record<string, unknown>
  return (
    typeof o.shellClientId === "string" &&
    typeof o.hostId === "string" &&
    typeof o.gen === "number" &&
    Number.isSafeInteger(o.gen)
  )
}

/** Shape check: whatever is stored may come from another Shell version. */
export function sanitizePersistedState(value: unknown): PersistedState {
  const out = emptyPersistedState()
  if (typeof value !== "object" || value === null) return out
  const v = value as Record<string, unknown>
  if (isOwner(v.owner)) out.owner = { ...v.owner }
  if (typeof v.lastGen === "number" && Number.isSafeInteger(v.lastGen)) {
    out.lastGen = v.lastGen
  }
  if (typeof v.bindings === "object" && v.bindings !== null) {
    for (const [id, gen] of Object.entries(v.bindings)) {
      if (typeof gen === "number" && Number.isSafeInteger(gen)) {
        out.bindings[id] = gen
      }
    }
  }
  if (typeof v.buildId === "string") out.buildId = v.buildId
  out.lastGen = Math.max(out.lastGen, out.owner?.gen ?? 0)
  return out
}

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    request.onsuccess = () => resolve(request.result)
    request.onerror = () => reject(request.error)
  })
}

let dbPromise: Promise<IDBDatabase> | null = null

function openDb(): Promise<IDBDatabase> {
  if (!dbPromise) {
    dbPromise = new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open(DB_NAME, DB_VERSION)
      request.onupgradeneeded = () => {
        const db = request.result
        if (!db.objectStoreNames.contains(STORE)) db.createObjectStore(STORE)
      }
      request.onsuccess = () => {
        const db = request.result
        // Another worker version upgrading the database: step aside.
        db.onversionchange = () => {
          db.close()
          dbPromise = null
        }
        resolve(db)
      }
      request.onerror = () => reject(request.error)
      request.onblocked = () => reject(new Error("IndexedDB open blocked"))
    })
    dbPromise.catch(() => {
      dbPromise = null
    })
  }
  return dbPromise
}

export async function loadPersistedState(): Promise<PersistedState> {
  const db = await openDb()
  const tx = db.transaction(STORE, "readonly")
  const value = await requestResult(tx.objectStore(STORE).get(KEY))
  return sanitizePersistedState(value)
}

export async function savePersistedState(state: PersistedState): Promise<void> {
  const db = await openDb()
  const tx = db.transaction(STORE, "readwrite")
  tx.objectStore(STORE).put(
    {
      owner: state.owner,
      lastGen: state.lastGen,
      bindings: state.bindings,
      buildId: state.buildId,
    },
    KEY
  )
  await new Promise<void>((resolve, reject) => {
    tx.oncomplete = () => resolve()
    tx.onerror = () => reject(tx.error)
    tx.onabort = () => reject(tx.error)
  })
}
