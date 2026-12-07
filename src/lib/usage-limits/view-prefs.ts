import { create } from "zustand"

/**
 * The Token usage page's two view choices: which tab shows ("Usage" /
 * "Limits", in the title strip) and how the limits read ("used" / "left", in
 * the limits toolbar). Only the readout is remembered, read synchronously from
 * localStorage when the module loads; the tab is set by whichever entry opens
 * the page (the status bar's usage or limits entry, the composer's link).
 *
 * A store rather than a context: the title strip and the page are drawn by
 * different hosts (the route's strip and its page), with no provider shared
 * by both.
 */

export type TokenUsageTab = "usage" | "limits"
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
  tab: TokenUsageTab
  readout: LimitsReadout
  setTab: (tab: TokenUsageTab) => void
  setReadout: (readout: LimitsReadout) => void
}

export const useUsageViewPrefs = create<UsageViewPrefs>((set) => ({
  tab: "usage",
  readout: load(LIMITS_READOUT_KEY, ["used", "left"] as const) ?? "used",
  setTab: (tab) => set((s) => (s.tab === tab ? s : { tab })),
  setReadout: (readout) => {
    save(LIMITS_READOUT_KEY, readout)
    set((s) => (s.readout === readout ? s : { readout }))
  },
}))
