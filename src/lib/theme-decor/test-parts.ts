import { PARTS } from "./compile"
import type { DecorPart } from "./types"

/**
 * The element at or around `element` that a theme's look of `part` is put on,
 * with `state` its look in that state; `null` when the selectors in
 * `compile.ts` do not find it. For tests that render the real component: a
 * marker or a class lost from its DOM is lost to every theme.
 */
export function decorPartOf(
  element: Element,
  part: DecorPart,
  state?: "active"
): Element | null {
  const { base, active = "" } = PARTS[part]
  const at = base.map((selector) => (state ? selector + active : selector))
  return element.closest(at.join(", "))
}
