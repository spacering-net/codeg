import { create } from "zustand"

/**
 * Display preferences for subscription limits ("used" / "left", which window
 * represents an account in the status bar, and whether to show the amber dot
 * when a model-specific sub-limit hits 100%), remembered in localStorage and
 * synced across open windows via the `storage` event.
 *
 * A store rather than a context: the limits page, the status-bar summary and
 * the composer's popover all read it, with no provider shared by them.
 */

export type LimitsReadout = "used" | "left"
export type StatusBarHeadlineMode = "primary" | "highest" | "session" | "weekly"

export const LIMITS_READOUT_KEY = "codeg.usageLimits.readout"
export const LIMITS_HEADLINE_KEY = "codeg.usageLimits.statusBarHeadline"
export const LIMITS_SCOPED_DOT_KEY = "codeg.usageLimits.showScopedDot"
export const LIMITS_HOVER_PREVIEW_KEY = "codeg.usageLimits.hoverPreview"

const READOUT_VALUES = ["used", "left"] as const
const HEADLINE_VALUES = ["primary", "highest", "session", "weekly"] as const

function loadEnum<T extends string>(
  raw: string | null,
  allowed: readonly T[]
): T | null {
  return raw !== null && allowed.includes(raw as T) ? (raw as T) : null
}

function load<T extends string>(key: string, allowed: readonly T[]): T | null {
  if (typeof window === "undefined") return null
  try {
    return loadEnum(localStorage.getItem(key), allowed)
  } catch {
    return null
  }
}

function loadBool(key: string, fallback: boolean): boolean {
  if (typeof window === "undefined") return fallback
  try {
    const raw = localStorage.getItem(key)
    if (raw === "true") return true
    if (raw === "false") return false
    return fallback
  } catch {
    return fallback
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
  statusBarHeadline: StatusBarHeadlineMode
  setStatusBarHeadline: (mode: StatusBarHeadlineMode) => void
  showScopedDot: boolean
  setShowScopedDot: (show: boolean) => void
  hoverPreview: boolean
  setHoverPreview: (enabled: boolean) => void
}

export const useUsageViewPrefs = create<UsageViewPrefs>((set) => ({
  readout: load(LIMITS_READOUT_KEY, READOUT_VALUES) ?? "used",
  setReadout: (readout) => {
    save(LIMITS_READOUT_KEY, readout)
    set((s) => (s.readout === readout ? s : { readout }))
  },
  statusBarHeadline: load(LIMITS_HEADLINE_KEY, HEADLINE_VALUES) ?? "primary",
  setStatusBarHeadline: (statusBarHeadline) => {
    save(LIMITS_HEADLINE_KEY, statusBarHeadline)
    set((s) =>
      s.statusBarHeadline === statusBarHeadline ? s : { statusBarHeadline }
    )
  },
  showScopedDot: loadBool(LIMITS_SCOPED_DOT_KEY, true),
  setShowScopedDot: (showScopedDot) => {
    save(LIMITS_SCOPED_DOT_KEY, String(showScopedDot))
    set((s) => (s.showScopedDot === showScopedDot ? s : { showScopedDot }))
  },
  hoverPreview: loadBool(LIMITS_HOVER_PREVIEW_KEY, true),
  setHoverPreview: (hoverPreview) => {
    save(LIMITS_HOVER_PREVIEW_KEY, String(hoverPreview))
    set((s) => (s.hoverPreview === hoverPreview ? s : { hoverPreview }))
  },
}))

if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === null) {
      useUsageViewPrefs.setState({
        readout: "used",
        statusBarHeadline: "primary",
        showScopedDot: true,
        hoverPreview: true,
      })
    } else if (event.key === LIMITS_READOUT_KEY) {
      const next = loadEnum(event.newValue, READOUT_VALUES) ?? "used"
      useUsageViewPrefs.setState((s) =>
        s.readout === next ? s : { readout: next }
      )
    } else if (event.key === LIMITS_HEADLINE_KEY) {
      const next = loadEnum(event.newValue, HEADLINE_VALUES) ?? "primary"
      useUsageViewPrefs.setState((s) =>
        s.statusBarHeadline === next ? s : { statusBarHeadline: next }
      )
    } else if (event.key === LIMITS_SCOPED_DOT_KEY) {
      const next = event.newValue === "false" ? false : true
      useUsageViewPrefs.setState((s) =>
        s.showScopedDot === next ? s : { showScopedDot: next }
      )
    } else if (event.key === LIMITS_HOVER_PREVIEW_KEY) {
      const next = event.newValue === "false" ? false : true
      useUsageViewPrefs.setState((s) =>
        s.hoverPreview === next ? s : { hoverPreview: next }
      )
    }
  })
}
