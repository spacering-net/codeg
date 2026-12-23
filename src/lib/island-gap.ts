/**
 * The gap between the desktop workspace's islands (Appearance setting).
 *
 * The CSS side is `--island-gap` in globals.css, switched by
 * `<html data-island-gap>`; the sizes here mirror it for the layout's pixel
 * math (the panels share the width the gaps leave them).
 */
export type IslandGap = "compact" | "medium" | "roomy"

export const ISLAND_GAPS: readonly IslandGap[] = ["compact", "medium", "roomy"]

/** The default carries no `data-island-gap`: it is the `:root` value. */
export const DEFAULT_ISLAND_GAP: IslandGap = "medium"

/** Each gap in rem, as `--island-gap` has it. */
export const ISLAND_GAP_REM: Record<IslandGap, number> = {
  compact: 0.25,
  medium: 0.375,
  roomy: 0.5,
}

export function isIslandGap(value: unknown): value is IslandGap {
  return value === "compact" || value === "medium" || value === "roomy"
}

/** The gap in px at an app zoom (a percent; the root font size is
 *  16px × zoom / 100). */
export function islandGapPx(gap: IslandGap, zoom = 100): number {
  return (ISLAND_GAP_REM[gap] * 16 * zoom) / 100
}
