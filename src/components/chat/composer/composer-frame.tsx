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
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type RefObject,
} from "react"

import { useReducedMotion } from "@/hooks/use-chat-motion"
import { cn } from "@/lib/utils"

const HEIGHT_MS = 180

/** The composer's bare controls — the "+" and the agent settings chip: no
 *  fill at rest, a pill of the theme colour chosen in Appearance settings
 *  (`--primary`) on hover and while their menu is open (translucent, so it
 *  also sits over a workspace background image), the ink brightening with
 *  it. `border-0`: the button's
 *  transparent border would clip the pill a pixel short of the send
 *  button's on each side. */
export const COMPOSER_HOVER_PILL =
  "rounded-4xl border-0 bg-transparent text-muted-foreground hover:bg-primary/10 hover:text-foreground aria-expanded:bg-primary/10 aria-expanded:text-foreground dark:hover:bg-primary/15 dark:aria-expanded:bg-primary/15"

/**
 * The two boxes' shared measure — the conversation's and the assistant's, on
 * every screen — so they read as one: 2rem buttons, and 0.5rem everywhere
 * round them. The frame keeps 0.5rem in from the border on every side and
 * 0.5rem between its rows (`COMPOSER_FRAME_PAD`); along a row, every part
 * after the first stands 0.5rem off the one before it (`COMPOSER_CELL_GAP`,
 * the part's own margin rather than a column gap: a part with nothing in it
 * — no extension buttons — then takes no room at all). So on one line the
 * text starts 0.5rem past the "+", as the "+" stands 0.5rem in from the
 * border; open, the text starts where the "+" under it is drawn, not where
 * the button round it does — at rest only the glyph shows
 * (`COMPOSER_TEXT_OPEN`). The glyph's stroke starts 9.5px into its button in
 * the conversation's box (20px glyph) and 10.7px in the assistant's (16px),
 * and a letter about a pixel into its own line, so 0.5625rem over the
 * frame's 0.5rem lines both up to within a pixel. What the voice bar says
 * there starts at the same place (`COMPOSER_TEXT_INSET`). The text keeps
 * 0.25rem at its other side, and none at the top, where its 1.375rem line
 * already keeps about that much over its letters. An open shape names only
 * the rows it has (`composerOpenShape`): an empty row would still take its
 * 0.5rem. On one line the 1.375rem line (`codeg-composer-pill`, globals.css)
 * sits in 0.625rem of padding — a touch more under it than over, where the
 * letters' descenders hang — to stand the buttons' 2rem
 * (`COMPOSER_TEXT_LINE`). The box's ends are half the one line's height:
 * round (`COMPOSER_PILL_ROUND`).
 */
export const COMPOSER_FRAME_PAD = "gap-y-2 p-2"
export const COMPOSER_CELL_GAP = "ms-2"
export const COMPOSER_TEXT_LINE =
  "[&_.codeg-composer-scroll]:px-0 [&_.codeg-composer-scroll]:pt-[0.28125rem] [&_.codeg-composer-scroll]:pb-[0.34375rem]"
/** How far in from the frame's padding the open box's text starts: under it,
 *  the "+" glyph's own edge. `COMPOSER_TEXT_OPEN` has the same. */
export const COMPOSER_TEXT_INSET = "ps-2.25"
/** A block over the text — the pictures, a quote — starts at the same place,
 *  its edge drawn right at its side; and 0.25rem down, as far as the text's
 *  letters stand under the top of their line, so there is as much over the
 *  block as between it and the letters under it. */
export const COMPOSER_BLOCK_INSET = "ps-2.25 pt-1"
export const COMPOSER_TEXT_OPEN =
  "[&_.codeg-composer-scroll]:ps-2.25 [&_.codeg-composer-scroll]:pe-1 [&_.codeg-composer-scroll]:py-0"
/** 2rem buttons, 0.5rem of padding and a 1px border: half of one line. */
export const COMPOSER_PILL_ROUND = "rounded-[calc(var(--radius)*2.5)]"

export interface ComposerFrameShape {
  /** `grid-template-areas` */
  areas: string
  /** `grid-template-columns` */
  columns: string
}

/** An open shape of the rows given, the ones not there left out: each row
 *  one area across every column, the last (the buttons' row) as written. */
export function composerOpenShape(
  columns: string,
  rows: readonly (string | false | null | undefined)[],
  buttons: string
): ComposerFrameShape {
  const span = columns.trim().split(/\s+(?![^(]*\))/).length
  const full = rows
    .filter((row): row is string => typeof row === "string")
    .map((row) => `"${Array.from({ length: span }, () => row).join(" ")}"`)
  return { areas: [...full, `"${buttons}"`].join(" "), columns }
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

/** A block's height and width in layout pixels — the CSS ones, the same as
 *  the computed line height and `clientWidth`, whatever scale a transform
 *  (a zoomed canvas) draws it at. */
function layoutHeight(el: Element): number {
  return el instanceof HTMLElement
    ? el.offsetHeight
    : el.getBoundingClientRect().height
}
function layoutWidth(el: Element): number {
  return el instanceof HTMLElement
    ? el.offsetWidth
    : el.getBoundingClientRect().width
}

/** Whether the editor's text takes more than one line (`dom`: the editor's
 *  `.ProseMirror`). An empty document is one line — its placeholder takes no
 *  height — so only real lines count, blank ones included. */
export function textWraps(dom: HTMLElement): boolean {
  const first = dom.firstElementChild
  if (!first) return false
  if (dom.childElementCount > 1) return true
  const line = parseFloat(getComputedStyle(dom).lineHeight)
  return Number.isFinite(line) && layoutHeight(first) > line * 1.4
}

/** Whether the editor's text, now on the open box's wider line, would fit
 *  on one line `room` layout px wide: one block holding one line, its
 *  content no wider than that (a hard break or a second paragraph never
 *  fits). `scale`: how many screen px a layout px is drawn at (a range only
 *  measures on screen). */
function fitsOneLine(dom: HTMLElement, room: number, scale: number): boolean {
  if (dom.childElementCount !== 1) return false
  const first = dom.firstElementChild!
  const line = parseFloat(getComputedStyle(dom).lineHeight)
  if (!Number.isFinite(line) || layoutHeight(first) > line * 1.4) return false
  const range = document.createRange()
  // An engine that cannot measure a range (a test's): it stays open.
  if (typeof range.getBoundingClientRect !== "function") return false
  range.selectNodeContents(first)
  // A pixel or two to spare: what fits only just would wrap again.
  return range.getBoundingClientRect().width / scale <= room - 2
}

/** How many screen px one of `el`'s layout px is drawn at: 1 but under a
 *  scaling transform (a zoomed canvas). */
function drawScale(el: HTMLElement): number {
  const layout = el.offsetWidth
  if (!layout) return 1
  const drawn = el.getBoundingClientRect().width
  return drawn > 0 ? drawn / layout : 1
}

interface WrapEditor {
  view: { dom: HTMLElement }
  isEmpty: boolean
  on(event: "update", fn: () => void): unknown
  off(event: "update", fn: () => void): unknown
}

/**
 * Whether a box that folds to one line should be open for its text: from the
 * moment the text needs a second line on the one line, until it fits on it
 * again — or is gone. The one line's room is read off the frame's width less
 * what the one line spends on its buttons (measured while the box is on it);
 * the open box's line is wider, so the text is measured against the room it
 * would have, not the room it has, and the box never flaps at the wrap
 * point. Read on every edit and every change of the editor's size.
 * `ready`: the editor has mounted (it does after the first render); not
 * ready, the box is never open for its text. `openAnyway`: the box is open
 * for something else (a picture, a quote), so it is not on its one line.
 * `blank`: for a box whose one line has less room while it holds nothing (the
 * settings' values beside it) — whether it is drawn that way (`drawn`), and
 * whether it holds nothing now (`now`). What lands in it at once (a paste, a
 * whole phrase from the input method) is then measured on the line it gets,
 * not on the narrower one it landed on.
 */
export function useTextWrapped(
  editorRef: RefObject<{ getEditor(): WrapEditor | null } | null>,
  ready: boolean,
  openAnyway: boolean,
  blank?: { drawn: boolean; now: () => boolean }
): boolean {
  const [wrapped, setWrapped] = useState(false)
  const line = !(ready && wrapped) && !openAnyway
  // `overhead`: how much of the frame's width is not the text's on the one
  // line ("+", the settings, send, the padding) — so the one line's room is
  // known while the box is open, and follows the frame's width (a phone
  // turned sideways).
  const state = useRef({
    wrapped,
    line,
    blank,
    overhead: null as number | null,
  })
  // Before the size observer hears of the new shape: it must read the room
  // off the one line, never off the open box's.
  useLayoutEffect(() => {
    state.current.wrapped = wrapped
    state.current.line = line
    state.current.blank = blank
  })
  // Back on its one line from something else that held it open (a picture
  // removed, a suggestion taken): measured now, before it is painted, so a
  // text too long for the line opens it again in the same frame rather than
  // showing on the one line for a frame first. The same once the line is drawn
  // for the text it now holds (`blank`).
  const drawnBlank = blank?.drawn ?? false
  const remeasure = useRef<(() => void) | null>(null)
  useLayoutEffect(() => {
    if (line) remeasure.current?.()
  }, [line, drawnBlank])
  useEffect(() => {
    if (!ready) return
    const editor = editorRef.current?.getEditor()
    if (!editor) return
    const dom = editor.view.dom
    const frame = dom.closest<HTMLElement>("[data-composer-shape]")
    const check = () => {
      const now = state.current
      // `isEmpty` is true of blank paragraphs too, however many: only a single
      // one is a box holding nothing, the rest are lines to open for.
      if (editor.isEmpty && dom.childElementCount <= 1) {
        if (now.wrapped) setWrapped(false)
        return
      }
      if (!now.wrapped) {
        // Only on the one line: open for something else, its line is not
        // the one the text has to fit on. Nor is one still drawn blank: it is
        // measured again as soon as it is drawn for the text.
        if (now.blank?.drawn && !now.blank.now()) return
        if (now.line && textWraps(dom)) setWrapped(true)
        return
      }
      if (
        frame &&
        now.overhead != null &&
        fitsOneLine(dom, frame.clientWidth - now.overhead, drawScale(frame))
      )
        setWrapped(false)
    }
    const measure = () => {
      // The one line's room: its block's width (a block is as wide as the
      // line, whatever it holds).
      const first = dom.firstElementChild
      if (state.current.line && frame && first) {
        state.current.overhead = frame.clientWidth - layoutWidth(first)
      }
      check()
    }
    const ro =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure)
    ro?.observe(dom)
    if (frame) ro?.observe(frame)
    editor.on("update", check)
    remeasure.current = measure
    measure()
    return () => {
      remeasure.current = null
      ro?.disconnect()
      editor.off("update", check)
    }
  }, [ready, editorRef])
  // Not ready: nothing is measured, so nothing holds it open.
  return ready && wrapped
}
