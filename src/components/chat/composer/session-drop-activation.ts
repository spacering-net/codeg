"use client"

import { createContext } from "react"

/** Activates the receiving pane, returning true if it became active. */
export const SessionDropActivationContext = createContext<
  (() => boolean) | null
>(null)
