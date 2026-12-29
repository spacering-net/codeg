"use client"

import { useSyncExternalStore } from "react"
import type { ConversationJumper } from "./conversation-jumper"

/**
 * The tint over the row a jump landed on, there for `JUMP_HIGHLIGHT_MS`. It
 * lies over the row's column inside the virtual row, which is positioned, so
 * nothing in the row moves for it. Its last half second it fades, or stands
 * till the end where motion is off.
 */
export function JumpHighlight({
  jumper,
  rowKey,
}: {
  jumper: ConversationJumper
  rowKey: string
}) {
  const highlighted = useSyncExternalStore(
    jumper.subscribe,
    () => jumper.read().highlightedKey === rowKey,
    () => false
  )
  if (!highlighted) return null
  return (
    <div
      aria-hidden="true"
      data-jump-highlight=""
      className="chat-row-w pointer-events-none absolute inset-0 mx-auto animate-out rounded-xl bg-primary/10 delay-1500 duration-500 fade-out-0 fill-mode-forwards motion-reduce:animate-none"
    />
  )
}
