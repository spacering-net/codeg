import { useState, type FocusEvent, type KeyboardEvent } from "react"

/**
 * Roving focus for a group of option buttons: one tab stop per group (the
 * current value until the user moves), arrows move focus without committing —
 * Enter/Space picks. A radio group would select on focus, and every pick made
 * with these (the composer's agent settings) is a live session change.
 * Tracked by option key rather than position, so an update that reorders the
 * options while they are on screen keeps the tab stop on the option that has
 * focus.
 */
export function useRovingFocus(keys: string[], currentKey: string | null) {
  const [focused, setFocused] = useState<string | null>(null)
  const stop =
    focused !== null && keys.includes(focused)
      ? focused
      : currentKey !== null && keys.includes(currentKey)
        ? currentKey
        : (keys[0] ?? null)
  return {
    groupProps: {
      onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
        const step = arrowStep(event)
        if (step === null) return
        const items = Array.from(
          event.currentTarget.querySelectorAll<HTMLElement>("[data-roving]")
        )
        const index = items.indexOf(document.activeElement as HTMLElement)
        if (index < 0 || items.length === 0) return
        event.preventDefault()
        const next =
          step === "first"
            ? 0
            : step === "last"
              ? items.length - 1
              : (index + step + items.length) % items.length
        items[next]?.focus()
      },
      onBlur: (event: FocusEvent<HTMLElement>) => {
        // Leaving the group hands the tab stop back to the current value.
        if (!event.currentTarget.contains(event.relatedTarget as Node | null))
          setFocused(null)
      },
    },
    itemProps: (key: string) => ({
      "data-roving": "",
      tabIndex: key === stop ? 0 : -1,
      onFocus: () => setFocused(key),
    }),
  }
}

function arrowStep(
  event: KeyboardEvent<HTMLElement>
): number | "first" | "last" | null {
  const rtl = getComputedStyle(event.currentTarget).direction === "rtl"
  switch (event.key) {
    case "ArrowUp":
      return -1
    case "ArrowDown":
      return 1
    case "ArrowLeft":
      return rtl ? 1 : -1
    case "ArrowRight":
      return rtl ? -1 : 1
    case "Home":
      return "first"
    case "End":
      return "last"
    default:
      return null
  }
}
