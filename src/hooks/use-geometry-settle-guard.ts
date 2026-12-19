import { useInsertionEffect, useMemo, useRef } from "react"

/**
 * Tells a react-resizable-panels `onLayout` handler whether the panels'
 * geometry (the px they share) changed in a commit whose layout hasn't been
 * re-applied yet.
 *
 * When the geometry changes, the px-derived min/max percentages change with
 * it, and each Panel re-clamps the layout from its own layout effect — before
 * the owner's layout effects run, and through the onLayout the group still
 * holds from the previous render. That report is the library catching up, not
 * a user resize, and must not be persisted. The latest geometry is recorded in
 * an insertion effect, which runs before any layout effect of the commit, so
 * even that stale onLayout reads it; the owner calls `markApplied` from its
 * layout effect once it has re-applied the layout for the new geometry.
 */
export function useGeometrySettleGuard(geometry: number) {
  const latestRef = useRef(geometry)
  const appliedRef = useRef(geometry)

  useInsertionEffect(() => {
    latestRef.current = geometry
  }, [geometry])

  // Stable for the component's lifetime, so it can sit in effect and callback
  // dependency lists without re-running them.
  return useMemo(
    () => ({
      markApplied: () => {
        appliedRef.current = latestRef.current
      },
      isSettled: () => latestRef.current === appliedRef.current,
    }),
    []
  )
}
