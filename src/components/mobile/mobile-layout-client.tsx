"use client"

import type { ReactNode } from "react"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import { AppToaster } from "@/components/ui/app-toaster"
import { OverlaySafeAreaProvider } from "@/components/ui/overlay-safe-area"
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
      {/* Everything here is the phone UI's (see `MobileUiProvider`). */}
      <MobileUiProvider>
        <OverlaySafeAreaProvider>{children}</OverlaySafeAreaProvider>
      </MobileUiProvider>
      {/* Each with its ✕ (as the workspace's), a size a finger can hit, and
          under the notch rather than behind it, and beside a status bar at
          the side (an iPhone Duo's): sonner sizes a phone's toasts by the
          toaster's width. A toast can also be swiped up and away. */}
      <AppToaster
        position="top-center"
        duration={TOAST_DURATION_MS}
        closeButton
        className="max-[600px]:mr-[var(--safe-right)]! max-[600px]:ml-[var(--safe-left)]! max-[600px]:w-[calc(100%-var(--safe-left)-var(--safe-right))]!"
        mobileOffset={{
          top: "calc(var(--safe-top) + 0.5rem)",
          left: "0.5rem",
          right: "0.5rem",
        }}
        toastOptions={{
          classNames: { closeButton: "size-7! [&>svg]:size-3.5" },
        }}
      />
    </WorkspaceProviders>
  )
}
