import { create } from "zustand"

/**
 * How the limits read ("used" / "left", in the limits page's toolbar),
 * remembered and read synchronously from localStorage when the module loads.
 *
 * A store rather than a context: the limits page, the status-bar summary and
 * the composer's popover all read it, with no provider shared by them.
 */

export type LimitsReadout = "used" | "left"

export const LIMITS_READOUT_KEY = "codeg.usageLimits.readout"

function load<T extends string>(key: string, allowed: readonly T[]): T | null {
  if (typeof window === "undefined") return null
  try {
    const raw = localStorage.getItem(key)
    return allowed.includes(raw as T) ? (raw as T) : null
  } catch {
    return null
  }
}

function save(key: string, value: string): void {
  if (typeof window === "undefined") return
  try {
    localStorage.setItem(key, value)
  } catch {
    /* ignore */
  }
}

interface UsageViewPrefs {
  readout: LimitsReadout
  setReadout: (readout: LimitsReadout) => void
}

export const useUsageViewPrefs = create<UsageViewPrefs>((set) => ({
  readout: load(LIMITS_READOUT_KEY, ["used", "left"] as const) ?? "used",
  setReadout: (readout) => {
    save(LIMITS_READOUT_KEY, readout)
    set((s) => (s.readout === readout ? s : { readout }))
  },
}))
