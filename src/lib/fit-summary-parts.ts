/**
 * Which of the settings chip's values fit the room it has.
 *
 * The values keep their display order (model / effort / mode / …); what the
 * room decides is which of them stay, by priority — the model first, then
 * the mode, then the effort, then the rest, then the switches. A value is
 * shown only while every value of higher priority is: dropping the model to
 * fit the mode would leave a chip that says less about what matters most.
 *
 * Pure, so the widths can be anything a test likes; the chip measures them.
 */

export interface FitPart {
  key: string
  /** Natural width of the value's text, in px. */
  width: number
  /** Lower is kept first. */
  priority: number
}

export interface FitResult {
  /** The keys to show, in display order. */
  keys: string[]
  /** The one shown value cut short with an ellipsis, when even it alone does
   *  not fit at its natural width. */
  truncated: string | null
}

export interface FitOptions {
  /** Width of the separator drawn between two values. */
  separator: number
  /** The narrowest a cut-short value may be and still say something. */
  minTruncated: number
}

/**
 * @param parts in display order
 * @param available the width the values may take together (the chip's icon,
 *   chevron and padding already taken off)
 */
export function fitSummaryParts(
  parts: readonly FitPart[],
  available: number,
  { separator, minTruncated }: FitOptions
): FitResult {
  if (parts.length === 0) return { keys: [], truncated: null }
  const byPriority = parts
    .map((part, index) => ({ part, index }))
    .sort((a, b) => a.part.priority - b.part.priority || a.index - b.index)
  const kept = new Set<string>()
  let used = 0
  for (const { part } of byPriority) {
    const next = used + (kept.size > 0 ? separator : 0) + part.width
    if (next > available) break
    kept.add(part.key)
    used = next
  }
  if (kept.size === 0) {
    const first = byPriority[0].part
    if (available >= minTruncated) {
      return { keys: [first.key], truncated: first.key }
    }
    return { keys: [], truncated: null }
  }
  return {
    keys: parts.filter((part) => kept.has(part.key)).map((part) => part.key),
    truncated: null,
  }
}
