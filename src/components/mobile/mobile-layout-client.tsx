"use client"

import type { ReactNode } from "react"

import { AppToaster } from "@/components/ui/app-toaster"
import { WorkspaceProviders } from "@/components/workspace/workspace-providers"

// As long as the workspace keeps its toasts (`app/workspace/layout.tsx`).
const TOAST_DURATION_MS = 15000

/**
 * Everything the workspace runs on, with the phone's own tabs: the tab store
 * in local mode, so nothing opened here reaches another client's tab strip
 * (plan §1.1).
 */
export function MobileLayoutClient({ children }: { children: ReactNode }) {
  return (
    <WorkspaceProviders tabSync="local">
      {children}
      <AppToaster position="top-center" duration={TOAST_DURATION_MS} />
    </WorkspaceProviders>
  )
}
