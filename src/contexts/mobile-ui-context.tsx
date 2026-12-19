"use client"

import { createContext, useContext, type ReactNode } from "react"

/**
 * Whether what is under it is the phone UI's (`/mobile`), which shares the
 * desktop's components and differs from it in a few places of theirs:
 *
 * - An input box stays one line — "+", the text, the agent's icon, send —
 *   even while it is typed in, and opens (the text over its row of buttons,
 *   the settings spelled out as far as the row has room) only once the text
 *   needs a second line; its placeholder is a short one.
 * - A conversation's column runs to the page's own margins: no gutter kept
 *   for the width handles a phone has no use for.
 * - The new conversation's page has no mode cards or skills under its
 *   heading (nor their switch in the settings).
 *
 * The desktop's are unchanged.
 */
const MobileUiContext = createContext(false)

export function MobileUiProvider({ children }: { children: ReactNode }) {
  return <MobileUiContext.Provider value>{children}</MobileUiContext.Provider>
}

export function useMobileUi(): boolean {
  return useContext(MobileUiContext)
}
