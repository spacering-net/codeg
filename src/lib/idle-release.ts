/**
 * How long an open-but-inactive tab keeps its agent alive.
 *
 * Stored in `localStorage` rather than through the backend: the value only
 * steers this client's keepalive timer, so there is nothing for the server to
 * enforce, and a per-machine value matches the other appearance-style
 * preferences (see `appearance-provider.tsx`). `localStorage` also broadcasts
 * across windows via the `storage` event, which keeps a second window's timer
 * in step.
 *
 * Storage can be missing or throw (private mode, an opaque origin, a test
 * environment without one). Every access falls back to a module-local value so
 * the setting still holds for the life of the window instead of taking the
 * keepalive timer down with it.
 */
import {
  CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES,
  CONNECTION_IDLE_RELEASE_OPTIONS,
  CONNECTION_IDLE_RELEASE_STORAGE_KEY,
} from "@/lib/constants"

export const IDLE_RELEASE_CHANGED_EVENT = "codeg:idle-release-changed"

/** Last value written, used when `localStorage` is unavailable. */
let memoryValue: string | null = null

function storage(): Storage | null {
  try {
    if (typeof window === "undefined") return null
    return window.localStorage ?? null
  } catch {
    return null
  }
}

function readRaw(): string | null {
  const store = storage()
  if (!store) return memoryValue
  try {
    const value = store.getItem(CONNECTION_IDLE_RELEASE_STORAGE_KEY)
    return value ?? memoryValue
  } catch {
    return memoryValue
  }
}

/** Minutes after which a background tab stops being kept warm. 0 = never. */
export function readIdleReleaseMinutes(): number {
  const raw = readRaw()
  if (raw === null) return CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES
  const parsed = Number.parseInt(raw, 10)
  if (!Number.isFinite(parsed) || parsed < 0) {
    return CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES
  }
  return parsed
}

export function writeIdleReleaseMinutes(minutes: number): void {
  const next = Number.isFinite(minutes) && minutes > 0 ? Math.floor(minutes) : 0
  const raw = String(next)
  memoryValue = raw
  const store = storage()
  if (store) {
    try {
      store.setItem(CONNECTION_IDLE_RELEASE_STORAGE_KEY, raw)
    } catch {
      // Nothing to do: `memoryValue` already carries it for this window.
    }
  }
  if (typeof window !== "undefined") {
    window.dispatchEvent(new Event(IDLE_RELEASE_CHANGED_EVENT))
  }
}

/** True when the value is one the settings picker offers. */
export function isKnownIdleReleaseMinutes(minutes: number): boolean {
  return (CONNECTION_IDLE_RELEASE_OPTIONS as readonly number[]).includes(minutes)
}
