"use client"

/**
 * Spinners on one phase (10.8): every spinner and working ring mounts with
 * its animation started "now mod period" ago, so all of them on the screen
 * point the same way however late each mounted. Read once, at mount: the
 * clock then keeps them together.
 */

import {
  useCallback,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react"

import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"

/** The small spinner's period and the running one's (`--motion-spin-small`,
 *  `--motion-spin`). */
export const SPIN_SMALL_MS = 700
export const SPIN_MS = 1200

/** The animation delay that puts a loop of `periodMs` on the shared phase
 *  at `now`. */
export function syncedDelay(
  periodMs: number,
  now: number = Date.now()
): string {
  const period = Math.max(1, Math.round(periodMs))
  return `-${((now % period) + period) % period}ms`
}

/** The style that puts a loop of `periodMs` on the shared phase, fixed at
 *  mount. */
export function useSyncedSpin(periodMs: number = SPIN_MS): CSSProperties {
  const [style] = useState<CSSProperties>(() => ({
    animationDelay: syncedDelay(periodMs),
  }))
  return style
}

/**
 * Ref callback that stamps `animationDelay` on the shared phase at mount and
 * re-stamps it before paint whenever an `OverlayHostHiddenProvider` transitions
 * from hidden to visible (matching `animation-name: none` in globals.css so
 * revealed spinners restart in phase without extra React renders).
 */
export function useSyncedSpinRef(
  periodMs: number = SPIN_MS
): (element: HTMLElement | null) => void {
  const hostHidden = useOverlayHostHidden()
  const elRef = useRef<HTMLElement | null>(null)
  const wasHiddenRef = useRef(hostHidden)

  useLayoutEffect(() => {
    const wasHidden = wasHiddenRef.current
    wasHiddenRef.current = hostHidden
    if (wasHidden && !hostHidden && elRef.current) {
      elRef.current.style.animationDelay = syncedDelay(periodMs)
    }
  }, [hostHidden, periodMs])

  return useCallback(
    (element: HTMLElement | null) => {
      elRef.current = element
      if (element) {
        element.style.animationDelay = syncedDelay(periodMs)
      }
    },
    [periodMs]
  )
}
