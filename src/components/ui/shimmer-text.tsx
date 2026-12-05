import type { ComponentProps } from "react"

import { cn } from "@/lib/utils"

/**
 * The light that sweeps a running label (globals.css `.activity-shimmer`):
 * placed in the label, after its text, on a label that carries
 * `activity-shimmer`. Its accent copy of the words is generated from `text`
 * (`::before`), so the page holds them once — nothing doubled to select,
 * copy, find or read out. For a label that is not a plain span (a button, a
 * paragraph); a span is `ShimmerText`.
 */
export function ShimmerLight({
  text,
  still = false,
}: {
  text: string
  /** Held where a turn starts, off the label: for a label outside the chat's
   *  `.chat-motion-scope` (a popover is portaled out of it) that should still
   *  stop when the chat's animations are off. */
  still?: boolean
}) {
  return (
    <span
      aria-hidden="true"
      className="activity-shimmer-light"
      data-text={text}
      data-still={still ? "" : undefined}
    />
  )
}

/**
 * A label that shimmers while `active`: muted, with a light in the theme's
 * colour sweeping across it, run by the compositor alone. Inactive, it is the
 * span it wraps, as `className` styles it — the same element either way, so
 * the light comes and goes without the label being drawn anew.
 *
 * A truncated label must be the box that truncates (`truncate` here, not on
 * a parent): in a truncating parent it is one box, put away whole for the
 * ellipsis. It must have no inline padding.
 */
export function ShimmerText({
  active,
  still,
  className,
  children,
  ...props
}: Omit<ComponentProps<"span">, "children"> & {
  /** Required: a label that may be live says so either way. */
  active: boolean
  /** See `ShimmerLight`. */
  still?: boolean
  children: string
}) {
  return (
    <span {...props} className={cn(className, active && "activity-shimmer")}>
      {children}
      {active ? <ShimmerLight text={children} still={still} /> : null}
    </span>
  )
}
