"use client"

/**
 * The corners of what a message draws in the list. Every surface a message
 * is made of — a bubble, a card that is a message of its own
 * (`CardMessage`), a reply's card, last night's tidy-ups — has the same
 * corners, so a run on one side holds together the same whatever it is
 * made of: round, but tight on its speaker's side at the top of every one,
 * and at the foot of all but the last before the other side, which closes
 * the run round.
 */

import { createContext, useContext } from "react"
import { Direction } from "radix-ui"

import { cn } from "@/lib/utils"

/**
 * A bubble's corners: round — past half a one-line bubble's height (12px of
 * padding around a 20px line), so the browser clamps them to a capsule while
 * a message is one line, and a longer one keeps the same round corners — but
 * tight on its speaker's side where a run on that side holds together: at
 * the top of every bubble, and at the foot of all but the last before the
 * other side (`tail`), which closes the run round. In rem, so app zoom
 * keeps them.
 */
export function bubbleCorners(side: "start" | "end", tail: boolean): string {
  return cn(
    "rounded-[1.375rem]",
    side === "start" ? "rounded-ss-[0.375rem]" : "rounded-se-[0.375rem]",
    !tail &&
      (side === "start" ? "rounded-es-[0.375rem]" : "rounded-ee-[0.375rem]")
  )
}

/** Where a card drawn here sits in its message: the side, and whether it
 *  closes the run (`tail`). `null`: not the message's own surface (inside
 *  a bubble or another card, or no message at all) — it keeps the corners
 *  of its own. */
export interface MessageCorners {
  side: "start" | "end"
  tail: boolean
}

/** Set by the message's frame (`MessageRow`) and by each card of a reply
 *  (its own `tail`); cleared by every surface that holds others. */
export const MessageCornersContext = createContext<MessageCorners | null>(null)

/**
 * A bubble's corners on a card, by the page's own direction rather than the
 * nearest `dir`: a card in a reply may sit in markdown's left-to-right
 * frame (a code block's, while it streams in), where the logical corners
 * of `bubbleCorners` would tighten the other edge from the bubble over it.
 */
function cardCorners(
  side: "start" | "end",
  tail: boolean,
  rtl: boolean
): string {
  const left = (side === "start") !== rtl
  return cn(
    "rounded-[1.375rem]",
    left ? "rounded-tl-[0.375rem]" : "rounded-tr-[0.375rem]",
    !tail && (left ? "rounded-bl-[0.375rem]" : "rounded-br-[0.375rem]")
  )
}

/** The corners a card takes as its message's surface, or `null` when it is
 *  not one: the outermost card in a message reads it. */
export function useMessageCorners(): string | null {
  const at = useContext(MessageCornersContext)
  const rtl = Direction.useDirection() === "rtl"
  return at ? cardCorners(at.side, at.tail, rtl) : null
}
