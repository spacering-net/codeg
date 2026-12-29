import { useLayoutEffect, type RefObject } from "react"

/**
 * What is hidden lets go of what was being typed, or selected, in it.
 *
 * A screen of the phone UI stays mounted under the next one, and the page's
 * caret stays in it: it outlives the focus of its editor. The WebKit of iOS
 * then has the page being edited still, and no list on the screens after it
 * follows a finger — what leaving a screen with the keyboard up came to.
 */
export function useReleaseEditing(
  ref: RefObject<HTMLElement | null>,
  hidden: boolean
): void {
  useLayoutEffect(() => {
    const element = ref.current
    if (!hidden || element === null) return
    const focused = document.activeElement
    if (focused instanceof HTMLElement && element.contains(focused)) {
      focused.blur()
    }
    const selection = document.getSelection()
    const anchor = selection?.anchorNode
    if (anchor && element.contains(anchor)) selection.removeAllRanges()
  }, [ref, hidden])
}
