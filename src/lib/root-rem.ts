/**
 * `rem` rems in CSS pixels at the root's font size now — which the
 * interface zoom (appearance settings) changes — for a width measured in
 * pixels against a breakpoint written in rems.
 */
export function remPx(rem: number): number {
  if (typeof window === "undefined") return rem * 16
  const size = parseFloat(getComputedStyle(document.documentElement).fontSize)
  return rem * (Number.isFinite(size) && size > 0 ? size : 16)
}
