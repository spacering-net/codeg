"use client"

import { createContext, useContext } from "react"
import type { ScrollToIndexOpts } from "virtua"

export interface MessageScrollContextValue {
  scrollToIndex: (index: number, opts?: ScrollToIndexOpts) => void
  /** Puts the top of a row `covered` px below that of the view, by what is
   *  measured so far; true when it was there. Once: `scrollToIndex` goes on
   *  while rows change their size, wherever the reader went meanwhile, and
   *  gives up when none was measured for 150 ms. */
  alignRow: (index: number, covered: number) => boolean
  /** Scrolls the transcript up to `element` when its top is above the view,
   *  letting go of the stream it was following; leaves it alone otherwise. */
  revealFromAbove: (element: Element) => void
}

const MessageScrollContext = createContext<MessageScrollContextValue | null>(
  null
)

export const MessageScrollProvider = MessageScrollContext.Provider

export function useMessageScroll(): MessageScrollContextValue | null {
  return useContext(MessageScrollContext)
}
