"use client"

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react"
import { detectPlatform } from "@/hooks/use-platform"
import { useIsMobile } from "@/hooks/use-mobile"
import {
  loadPersistedPanelState,
  savePersistedPanelState,
} from "@/lib/panel-state-storage"
import { isDesktop } from "@/lib/platform"
import { MAC_TRAFFIC_LIGHT_INSET } from "@/lib/window-chrome"

const STORAGE_KEY = "workspace:left-sidebar"

const DEFAULT_WIDTH = 320
// The sidebar header is the window's top-left edge: its top-left is reserved
// for the fixed window-chrome overlay (sidebar toggle + search) and its
// top-right holds the view controls, so it needs more room than the old 200.
const BASE_MIN_WIDTH = 224
const MAX_WIDTH = 900
const DEFAULT_IS_OPEN = true

/**
 * The narrowest the sidebar may be dragged. On the macOS desktop app the native
 * traffic lights sit at the header's far left, ahead of the chrome overlay, so
 * only there does the minimum add their inset (224 + 76 = 300). Windows, Linux
 * and the browser have no traffic lights: sized for them anyway, the column
 * bottomed out 76px wider than anything in it needs, which is why it read as
 * so much wider than on macOS. Both minimums leave the header the same room
 * for the overlay and the view controls.
 */
export function resolveSidebarMinWidth(): number {
  const macTrafficLights = isDesktop() && detectPlatform() === "macos"
  return BASE_MIN_WIDTH + (macTrafficLights ? MAC_TRAFFIC_LIGHT_INSET : 0)
}

interface SidebarContextValue {
  isOpen: boolean
  restored: boolean
  width: number
  minWidth: number
  maxWidth: number
  toggle: () => void
  setWidth: (w: number) => void
}

const SidebarContext = createContext<SidebarContextValue | null>(null)

/**
 * The sidebar's open state and toggle, without its width: the width changes
 * on every step of a drag, so a consumer that only closes the drawer (a
 * composer opening an extension panel) reads this one and does not
 * re-render while the sidebar is resized.
 */
export interface SidebarToggleValue {
  isOpen: boolean
  toggle: () => void
}

const SidebarToggleContext = createContext<SidebarToggleValue | null>(null)

export function useSidebarContext() {
  const ctx = useContext(SidebarContext)
  if (!ctx) {
    throw new Error("useSidebarContext must be used within SidebarProvider")
  }
  return ctx
}

/** The sidebar context, or `null` outside a `SidebarProvider` (a mount point
 *  that also renders outside the workbench shell). */
export function useOptionalSidebarContext(): SidebarContextValue | null {
  return useContext(SidebarContext)
}

/** {@link SidebarToggleValue}, or `null` outside a `SidebarProvider`. */
export function useOptionalSidebarToggle(): SidebarToggleValue | null {
  return useContext(SidebarToggleContext)
}

function clampWidth(width: number, minWidth: number) {
  return Math.max(minWidth, Math.min(MAX_WIDTH, width))
}

interface SidebarProviderProps {
  children: ReactNode
}

export function SidebarProvider({ children }: SidebarProviderProps) {
  const storageKey = STORAGE_KEY
  // The desktop column and the mobile drawer are different controls. A
  // visible column must not turn into a layer over a conversation when
  // the window narrows, or overwrite the desktop preference when dismissed.
  const narrow = useIsMobile()
  const [columnOpen, setColumnOpen] = useState(DEFAULT_IS_OPEN)
  const [drawerOpen, setDrawerOpen] = useState(false)
  const isOpen = narrow ? drawerOpen : columnOpen
  const [width, setWidthState] = useState(DEFAULT_WIDTH)
  const [restored, setRestored] = useState(false)
  // Platform-derived minimum (see resolveSidebarMinWidth); stable for the
  // session.
  const minWidth = useMemo(() => resolveSidebarMinWidth(), [])

  const toggle = useCallback(() => {
    if (narrow) setDrawerOpen((prev) => !prev)
    else setColumnOpen((prev) => !prev)
  }, [narrow])

  const setWidth = useCallback(
    (w: number) => {
      setWidthState(clampWidth(w, minWidth))
    },
    [minWidth]
  )

  useEffect(() => {
    const stored = loadPersistedPanelState(storageKey)
    // Hydrate from localStorage after mount to keep SSR/CSR markup consistent.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setColumnOpen(stored?.isOpen ?? DEFAULT_IS_OPEN)
    setWidthState(clampWidth(stored?.width ?? DEFAULT_WIDTH, minWidth))
    setRestored(true)
  }, [storageKey, minWidth])

  useEffect(() => {
    if (!restored) return
    savePersistedPanelState(storageKey, { isOpen: columnOpen, width })
  }, [columnOpen, restored, storageKey, width])

  const value = useMemo(
    () => ({
      isOpen,
      restored,
      width,
      minWidth,
      maxWidth: MAX_WIDTH,
      toggle,
      setWidth,
    }),
    [isOpen, restored, width, minWidth, toggle, setWidth]
  )

  const toggleValue = useMemo<SidebarToggleValue>(
    () => ({ isOpen, toggle }),
    [isOpen, toggle]
  )

  return (
    <SidebarContext.Provider value={value}>
      <SidebarToggleContext.Provider value={toggleValue}>
        {children}
      </SidebarToggleContext.Provider>
    </SidebarContext.Provider>
  )
}
