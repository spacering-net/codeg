"use client"

/**
 * The frame both input boxes share — the conversation's (`MessageInput`) and
 * the personal agent's — moved out of the agent's box, which had it first.
 *
 * One grid for both shapes: on one line ("+", the text, the send button,
 * whatever else the box puts on it) or open (the text over a row of buttons).
 * Only `grid-template-areas` changes between them, so the editor is never
 * remounted: it keeps its text, caret, focus and any composition the input
 * method is in the middle of, and on a touch device a tap on the one-line
 * placeholder is a tap on the real editor, which raises the keyboard.
 *
 * The frame's height eases to the grid's. Measured rather than animated with
 * `interpolate-size` / `field-sizing`: WebKit (the macOS and Linux desktops)
 * has neither. The first paint and an unchanged size write nothing, and
 * Reduce Motion takes the easing away.
 *
 * Every part is a child carrying its own `gridArea`. A part whose area the
 * current shape does not name must not be rendered (or must be `hidden`): a
 * grid item in an area the template lacks lands in an implicit track.
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type FocusEvent,
  type ReactNode,
  type RefObject,
} from "react"

import { useReducedMotion } from "@/hooks/use-chat-motion"
import { cn } from "@/lib/utils"

const HEIGHT_MS = 180

/** The "+": a wash of the text colour — apart from the box's own surface
 *  and from the theme colour the send button carries, translucent so it
 *  reads the same over a workspace background image — a shade deeper on
 *  hover and while its menu is open. */
export const COMPOSER_PLUS_FILL =
  "bg-foreground/[0.07] hover:bg-foreground/[0.12] aria-expanded:bg-foreground/[0.12] dark:bg-foreground/10 dark:hover:bg-foreground/15 dark:aria-expanded:bg-foreground/15"

export interface ComposerFrameShape {
  /** `grid-template-areas` */
  areas: string
  /** `grid-template-columns` */
  columns: string
}

interface ComposerFrameProps {
  open: boolean
  line: ComposerFrameShape
  expanded: ComposerFrameShape
  /** The grid's own classes (padding, alignment). */
  className?: string
  children: ReactNode
}

export function ComposerFrame({
  open,
  line,
  expanded,
  className,
  children,
}: ComposerFrameProps) {
  const reduced = useReducedMotion()
  const inner = useRef<HTMLDivElement | null>(null)
  const [height, setHeight] = useState<number | null>(null)
  const [eased, setEased] = useState(false)
  useLayoutEffect(() => {
    const el = inner.current
    if (!el || typeof ResizeObserver === "undefined") return
    let first = true
    const ro = new ResizeObserver(() => {
      const next = el.offsetHeight
      setHeight((prev) => (prev === next ? prev : next))
      if (first) {
        first = false
        requestAnimationFrame(() => setEased(true))
      }
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  const shape = open ? expanded : line
  const style: CSSProperties = {
    gridTemplateAreas: shape.areas,
    gridTemplateColumns: shape.columns,
  }

  return (
    // Bottom-anchored: while the height eases, what is cut is the top of the
    // text, never the buttons on the bottom row.
    <div
      className="flex flex-col justify-end overflow-hidden"
      data-composer-shape={open ? "open" : "line"}
      style={{
        height: height ?? undefined,
        transition:
          eased && !reduced ? `height ${HEIGHT_MS}ms ease-out` : undefined,
      }}
    >
      {/* `shrink-0`: at its own height while the frame eases around it, or it
          would measure the easing frame and never grow. */}
      <div
        ref={inner}
        className={cn("grid shrink-0 items-center", className)}
        style={style}
      >
        {children}
      </div>
    </div>
  )
}

/**
 * Whether the focus is in the box `ref` names — counting a menu or popover
 * opened from it (a portal outside the box), so the box does not fold to one
 * line under a menu that is still open. Such a menu hands the focus back to
 * its trigger as it closes, and the box's own blur decides from there.
 */
/** A trigger in the box whose menu or popover is open: ARIA's
 *  `aria-expanded`, or Radix's `data-state` (a context menu's trigger is the
 *  box itself and carries only that). */
function hasOpenLayer(box: HTMLElement): boolean {
  const open = '[aria-expanded="true"], [data-state="open"]'
  return box.matches(open) || box.querySelector(open) !== null
}

export function useComposerFocusWithin(ref: RefObject<HTMLElement | null>): {
  focused: boolean
  onFocusCapture: () => void
  onBlurCapture: (event: FocusEvent<HTMLElement>) => void
} {
  const [focused, setFocused] = useState(false)
  const onFocusCapture = useCallback(() => setFocused(true), [])
  const onBlurCapture = useCallback(
    (event: FocusEvent<HTMLElement>) => {
      const box = ref.current
      const next = event.relatedTarget
      if (!box) return
      if (next instanceof Node && box.contains(next)) return
      // Into a menu this box opened: still the box's.
      if (hasOpenLayer(box)) return
      setFocused(false)
    },
    [ref]
  )
  // A menu that closed without handing the focus back (the focus went to the
  // page) leaves nothing to blur: let go once nothing in the box is focused or
  // expanded any more.
  useEffect(() => {
    if (!focused) return
    const check = () => {
      const box = ref.current
      if (!box) return
      if (box.contains(document.activeElement)) return
      if (hasOpenLayer(box)) return
      // Focus in another layer (a menu's portal) is still this box's while its
      // trigger is expanded; otherwise it has gone.
      setFocused(false)
    }
    document.addEventListener("pointerup", check)
    document.addEventListener("keyup", check)
    return () => {
      document.removeEventListener("pointerup", check)
      document.removeEventListener("keyup", check)
    }
  }, [focused, ref])
  return { focused, onFocusCapture, onBlurCapture }
}
