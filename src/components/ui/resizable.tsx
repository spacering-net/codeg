"use client"

import * as React from "react"
import * as ResizablePrimitive from "react-resizable-panels"
import { cn } from "@/lib/utils"

function ResizablePanelGroup({
  className,
  style,
  ...props
}: React.ComponentProps<typeof ResizablePrimitive.PanelGroup>) {
  return (
    <ResizablePrimitive.PanelGroup
      className={cn(
        "flex h-full w-full data-[panel-group-direction=vertical]:flex-col",
        className
      )}
      style={{ ...style, overflow: "clip" }}
      {...props}
    />
  )
}

function ResizablePanel({
  ...props
}: React.ComponentProps<typeof ResizablePrimitive.Panel>) {
  return <ResizablePrimitive.Panel {...props} />
}

/**
 * The handle's look, shared with a handle drawn outside a panel group (a
 * side column of fixed width that sets `data-resize-handle-state` itself).
 *
 * The thickened hover/drag line is OPAQUE (--resize-handle-hover /
 * -drag in globals.css), not `bg-foreground/xx`: the handle box is 1px
 * wide, so a 5px line centred on it leaves a 1px core that neither
 * panel backs, and a translucent line lights up over that core wherever
 * the panels' own background differs from the page's — reading as two
 * lines with a seam between them.
 *
 * Collapsing a handle to nothing from a call site: `w-0` is enough for
 * a HORIZONTAL one (the base `w-px` below is unprefixed, so
 * tailwind-merge drops it), but a VERTICAL one needs
 * `data-[panel-group-direction=vertical]:h-0` — the base `h-px` is
 * variant-gated, twMerge keeps both, and the attribute selector wins
 * on specificity, so a bare `h-0` leaves the handle 1px tall and
 * invisible rather than gone.
 *
 * That same centring paints (5-1)/2 = 2px into each neighbouring
 * panel, and a native webview (a browser tab, an HTML preview) paints
 * back over its 2px — so while this line is thickened it reads 3px
 * beside a page and 5px beside plain DOM. The page is NOT inset to
 * make up for it: an inset is on screen always, this is only while
 * the pointer is here. The resting 1px line covers this box exactly
 * and overhangs nothing.
 */
export const RESIZE_HANDLE_CLASS =
  "relative z-20 flex w-px items-center justify-center overflow-visible [--resize-handle-thickness:1px] data-[resize-handle-state=hover]:[--resize-handle-thickness:5px] data-[resize-handle-state=drag]:[--resize-handle-thickness:5px] after:absolute after:inset-y-0 after:left-1/2 after:w-3 after:-translate-x-1/2 before:pointer-events-none before:absolute before:inset-y-0 before:left-1/2 before:h-full before:w-[var(--resize-handle-thickness)] before:-translate-x-1/2 before:bg-border before:transition-[width,height,background-color] before:duration-150 before:ease-out data-[resize-handle-state=hover]:before:bg-[var(--resize-handle-hover)] data-[resize-handle-state=drag]:before:bg-[var(--resize-handle-drag)] focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring focus-visible:ring-offset-1 data-[panel-group-direction=vertical]:h-px data-[panel-group-direction=vertical]:w-full data-[panel-group-direction=vertical]:after:inset-x-0 data-[panel-group-direction=vertical]:after:top-1/2 data-[panel-group-direction=vertical]:after:h-3 data-[panel-group-direction=vertical]:after:w-full data-[panel-group-direction=vertical]:after:-translate-y-1/2 data-[panel-group-direction=vertical]:after:translate-x-0 data-[panel-group-direction=vertical]:before:inset-x-0 data-[panel-group-direction=vertical]:before:inset-y-auto data-[panel-group-direction=vertical]:before:top-1/2 data-[panel-group-direction=vertical]:before:h-[var(--resize-handle-thickness)] data-[panel-group-direction=vertical]:before:w-full data-[panel-group-direction=vertical]:before:-translate-y-1/2 data-[panel-group-direction=vertical]:before:translate-x-0"

/**
 * The desktop workspace's handle (`variant="gap"`): the gap between two
 * islands on the canvas, `--island-gap` across, clear at rest. Hovered or
 * dragged, a small grip — a 0.25rem × 2rem capsule — shows in its middle
 * (`--gap-hover` / `--gap-drag`, globals.css); the gap itself stays canvas,
 * as a line or a tinted strip down it would sit oddly between two rounded
 * islands. The grab area reaches a little into both islands (12px in all),
 * as the gap itself is only 6–10px.
 */
const RESIZE_GAP_HANDLE_CLASS =
  "resize-gap relative z-20 flex shrink-0 items-center justify-center overflow-visible focus-visible:outline-none after:absolute after:inset-y-0 after:left-1/2 after:w-3 after:-translate-x-1/2 before:pointer-events-none before:absolute before:top-1/2 before:left-1/2 before:h-8 before:w-1 before:-translate-x-1/2 before:-translate-y-1/2 before:rounded-full before:bg-transparent before:transition-colors before:duration-150 before:ease-out data-[resize-handle-state=hover]:before:bg-[var(--gap-hover)] data-[resize-handle-state=drag]:before:bg-[var(--gap-drag)] focus-visible:before:bg-[var(--gap-drag)] data-[panel-group-direction=vertical]:w-full data-[panel-group-direction=vertical]:before:h-1 data-[panel-group-direction=vertical]:before:w-8 data-[panel-group-direction=vertical]:after:inset-x-0 data-[panel-group-direction=vertical]:after:top-1/2 data-[panel-group-direction=vertical]:after:h-3 data-[panel-group-direction=vertical]:after:w-full data-[panel-group-direction=vertical]:after:-translate-y-1/2 data-[panel-group-direction=vertical]:after:translate-x-0"

/** The gap's size along the group's axis: `--island-gap`, or nothing. */
const RESIZE_GAP_OPEN_CLASS =
  "w-[var(--island-gap)] data-[panel-group-direction=vertical]:h-[var(--island-gap)]"
const RESIZE_GAP_COLLAPSED_CLASS =
  "pointer-events-none w-0 after:hidden data-[panel-group-direction=vertical]:h-0"

/**
 * `belowChrome`: a column gap whose two sides open with the h-10
 * window-chrome row (tab strips, the sidebar's and aux panel's top rows)
 * and only then their islands. Up there the gap is just a break in that
 * row, with nothing to say it resizes anything, so the handle starts below
 * it and the break moves the window like the rest of the row.
 *
 * The library hit-tests the handle's own box (not its `::after`), grown on
 * every side by its default `hitAreaMargins` — 5px for a fine pointer, 15px
 * for a coarse one (its own `(pointer:coarse)` query, the one Tailwind's
 * `pointer-coarse:` uses) — so the box starts that much lower again, and
 * the grab area begins right at the islands' top edge either way. The drag
 * region is a child hung above the box: outside the box, so a press there
 * is the window's, not the handle's.
 */
const RESIZE_GAP_BELOW_CHROME_CLASS =
  "mt-[calc(2.5rem+5px)] pointer-coarse:mt-[calc(2.5rem+15px)]"
const GAP_CHROME_DRAG_CLASS =
  "absolute inset-x-0 bottom-full h-[calc(2.5rem+5px)] pointer-coarse:h-[calc(2.5rem+15px)]"

function ResizableHandle({
  withHandle,
  variant = "line",
  collapsed = false,
  belowChrome = false,
  className,
  children,
  ...props
}: React.ComponentProps<typeof ResizablePrimitive.PanelResizeHandle> & {
  withHandle?: boolean
  /** `gap`: the desktop workspace's gap between islands (see above). */
  variant?: "line" | "gap"
  /** `gap` only: the gap closes to nothing (its panel is collapsed). */
  collapsed?: boolean
  /** `gap` only, horizontal groups: leave the window-chrome row alone. */
  belowChrome?: boolean
}) {
  void withHandle
  const chromeInset = variant === "gap" && belowChrome
  return (
    <ResizablePrimitive.PanelResizeHandle
      className={cn(
        variant === "gap"
          ? [
              RESIZE_GAP_HANDLE_CLASS,
              collapsed ? RESIZE_GAP_COLLAPSED_CLASS : RESIZE_GAP_OPEN_CLASS,
              chromeInset && RESIZE_GAP_BELOW_CHROME_CLASS,
            ]
          : RESIZE_HANDLE_CLASS,
        className
      )}
      {...props}
    >
      {chromeInset && (
        <span
          aria-hidden
          data-tauri-drag-region
          className={GAP_CHROME_DRAG_CLASS}
        />
      )}
      {children}
    </ResizablePrimitive.PanelResizeHandle>
  )
}

export { ResizableHandle, ResizablePanel, ResizablePanelGroup }
