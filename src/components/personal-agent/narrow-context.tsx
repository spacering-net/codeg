"use client"

import { createContext, useContext } from "react"

import { useIsMobile } from "@/hooks/use-mobile"

const PersonalAgentNarrowContext = createContext<boolean | null>(null)

/** Set by the assistants page: whether it lays itself out for a narrow
 *  screen (its panel a drawer, its settings' navigation a select). */
export const PersonalAgentNarrowProvider = PersonalAgentNarrowContext.Provider

/** Whether the assistants page is laid out narrow — what the page decided,
 *  or, outside it, whether the viewport is a phone's. */
export function usePersonalAgentNarrow(): boolean {
  const decided = useContext(PersonalAgentNarrowContext)
  const isMobile = useIsMobile()
  return decided ?? isMobile
}
