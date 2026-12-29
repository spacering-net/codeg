"use client"

import { useCallback, useRef, useState, type RefObject } from "react"
import type {
  MouseEvent as ReactMouseEvent,
  PointerEvent as ReactPointerEvent,
} from "react"

import { isDirectPointer } from "@/lib/direct-pointer"

/** A non-blank text selection touching `container`. */
function hasTextSelectionWithin(container: HTMLElement | null): boolean {
  if (!container) return false
  const selection = window.getSelection()
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) {
    return false
  }
  if (!selection.toString().trim()) return false
  return selection.getRangeAt(0).intersectsNode(container)
}

/**
 * Controlled `open` state for a Radix `ContextMenu` over text, which gives way
 * to the system's own. A finger or a pen selects text by the gesture that opens
 * the menu, and iOS and Android then put a bubble with Copy, Paste and Select
 * all beside what is selected. The menu, which is modal, would cover it and
 * take the focus, and with it the selection and the on-screen keyboard.
 *
 * While `yields` says so, a press by touch or pen doesn't open the menu: not by
 * Radix's own 700 ms timer, nor by the `contextmenu` event Android sends. That
 * event isn't prevented either, or Android would leave its bubble out. A menu
 * nested in the trigger is not this one's to stop. The mouse and the keyboard
 * open it as ever.
 *
 * Spread `triggerProps` onto the trigger element and pass `open` and
 * `onOpenChange` to the `ContextMenu` root. `onOpenChange` here hears only of
 * what happens.
 */
export function useTouchMenuGuard(
  yields: () => boolean,
  onOpenChange?: (open: boolean) => void
) {
  const [open, setOpen] = useState(false)
  const touchPressRef = useRef(false)

  const onPointerDownCapture = useCallback(
    (event: ReactPointerEvent<HTMLElement>) => {
      touchPressRef.current = isDirectPointer(event.pointerType)
    },
    []
  )

  // The keyboard asks for the menu too (Shift+F10, the Menu key), with no press
  // of its own to tell it from the last touch by.
  const onKeyDownCapture = useCallback(() => {
    touchPressRef.current = false
  }, [])

  const onContextMenuCapture = useCallback(
    (event: ReactMouseEvent<HTMLElement>) => {
      if (!touchPressRef.current || !yields()) return
      const { target, currentTarget } = event
      const trigger =
        target instanceof Element
          ? target.closest("[data-slot=context-menu-trigger]")
          : null
      // Its trigger never hears of it, and so doesn't prevent it.
      if (trigger === currentTarget) event.stopPropagation()
    },
    [yields]
  )

  const handleOpenChange = useCallback(
    (next: boolean) => {
      if (next && touchPressRef.current && yields()) return
      setOpen(next)
      onOpenChange?.(next)
    },
    [yields, onOpenChange]
  )

  return {
    open,
    onOpenChange: handleOpenChange,
    triggerProps: {
      onPointerDownCapture,
      onKeyDownCapture,
      onContextMenuCapture,
    },
  }
}

/**
 * {@link useTouchMenuGuard} for a trigger that wraps selectable text and more
 * (the conversation transcript): the menu gives way once text inside
 * `containerRef` is selected. The browser selects before either open path fires
 * (Chromium selects the word before it dispatches `contextmenu`, and Radix's
 * 700 ms timer runs past the platform long-press delay). A long press on blank
 * space, with nothing selected, still opens the menu.
 */
export function useTouchSelectionMenuGuard(
  containerRef: RefObject<HTMLElement | null>
) {
  const yields = useCallback(
    () => hasTextSelectionWithin(containerRef.current),
    [containerRef]
  )
  return useTouchMenuGuard(yields)
}
