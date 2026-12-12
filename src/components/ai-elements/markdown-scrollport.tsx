"use client"

import { isValidElement, type ComponentProps, type ReactNode } from "react"
import { OverlayScrollbars, type PartialOptions } from "overlayscrollbars"
import {
  defaultComponents,
  type Components,
  type DefaultComponents,
} from "streamdown"

/** The first signs of a reader on a scrollport, any of which sets it up. */
const WAKE_EVENTS = ["pointerover", "wheel", "touchstart", "focusin"] as const

const SCROLLBARS: PartialOptions = {
  scrollbars: {
    theme: "os-theme-codeg",
    autoHide: "leave",
    clickScroll: true,
  },
}

/**
 * Give a scroll container another component renders — Streamdown's table and
 * code block — the app's overlay scrollbars, in place: the element stays the
 * scrollport and only gains the two scrollbars (OverlayScrollbars with the
 * viewport as its target), so its markup and classes stay its owner's. Returns
 * the teardown, which is what a React 19 ref callback returns.
 *
 * The scrollbars show only while the pointer is over the element, so they are
 * set up the first time it is — or the element is scrolled, touched or focused
 * — not for every table and code block a conversation opens with. Until then
 * the native scrollbar is hidden, as it would be under them.
 */
export function attachOverlayScrollport(node: HTMLElement): () => void {
  let instance: OverlayScrollbars | null = null
  const wake = () => {
    unlisten()
    instance = OverlayScrollbars(
      { target: node, elements: { viewport: node } },
      SCROLLBARS
    )
  }
  const unlisten = () => {
    for (const type of WAKE_EVENTS) node.removeEventListener(type, wake)
  }
  node.setAttribute("data-overlayscrollbars-initialize", "")
  for (const type of WAKE_EVENTS) {
    node.addEventListener(type, wake, { passive: true })
  }
  return () => {
    unlisten()
    instance?.destroy()
    node.removeAttribute("data-overlayscrollbars-initialize")
  }
}

/** A ref for an element that is itself the scrollport. Stable, so a memoized
 *  component handed it does not re-render, nor the scrollbars restart. */
export function overlayScrollportRef(node: HTMLElement | null) {
  return node ? attachOverlayScrollport(node) : undefined
}

/** Streamdown puts the table straight inside its scroll container. */
function tableScrollportRef(table: HTMLTableElement | null) {
  const port = table?.parentElement
  return port ? attachOverlayScrollport(port) : undefined
}

/** Hebrew, Arabic, Persian and their presentation forms: a table holding any
 *  of them reads right to left. */
const RTL_TEXT = /[\u0590-\u08FF\uFB50-\uFDFF\uFE70-\uFEFF]/

function holdsRtlText(node: ReactNode): boolean {
  if (typeof node === "string") return RTL_TEXT.test(node)
  if (typeof node === "number") return false
  if (Array.isArray(node)) return node.some(holdsRtlText)
  if (isValidElement(node)) {
    const children = (node.props as { children?: ReactNode }).children
    return holdsRtlText(children)
  }
  return false
}

/** Streamdown's own table — copy, download and full-screen controls and all —
 *  on the app's scrollbars, and in the direction of its own text: its cells
 *  already take theirs, but the column order is the table's, so a Persian
 *  table in an English reply used to keep its first column on the left.
 *
 *  `data-rtl` is the same fact for the page's stylesheet: the controls float
 *  in the table's own end corner, and an English page resolves `inset-inline-
 *  end` to the right whatever the table holds, so a Persian table would pin
 *  them over the start of the line above (`globals.css`). */
function ScrollportTable(props: ComponentProps<DefaultComponents["table"]>) {
  const rtl = holdsRtlText(props.children)
  return (
    <defaultComponents.table
      {...props}
      dir={rtl ? "rtl" : "auto"}
      data-rtl={rtl ? "" : undefined}
      ref={tableScrollportRef}
    />
  )
}

export const scrollportComponents: Components = { table: ScrollportTable }
