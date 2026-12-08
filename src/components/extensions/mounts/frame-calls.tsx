"use client"

/**
 * The frame bridge calls a mount point's frame panel makes to the window
 * that shows it (plan §8.5, phase two): `fileViewer/read`,
 * `fileViewer/write` (a file viewer, B5) and `timelineItem/read` (a
 * timeline item drawn by a frame panel, B2). They are served here in the
 * window, never by the backend: the mount point that renders
 * `<ExtensionPanelHost>` wraps it in `<MountFrameCallsProvider>` with its
 * handler, and the frame host answers these methods through
 * `useMountFrameCalls()` before anything goes to `extensions_frame_call`.
 *
 * Owner after K2: B5 (the frame host's routing, once FR2's frame changes
 * are merged); B2 provides the timeline item handler. The context itself
 * is final.
 */

import { createContext, useContext, type ReactNode } from "react"

/** The methods a mount point may answer for its frame panel. */
export const MOUNT_FRAME_METHODS = [
  "fileViewer/read",
  "fileViewer/write",
  "timelineItem/read",
] as const

export type MountFrameMethod = (typeof MOUNT_FRAME_METHODS)[number]

/** Whether `method` is one of {@link MOUNT_FRAME_METHODS}. */
export function isMountFrameMethod(method: string): method is MountFrameMethod {
  return (MOUNT_FRAME_METHODS as readonly string[]).includes(method)
}

/**
 * Answers one call. Rejects with an `ExtError`-shaped value
 * (`{ code, message }`, e.g. `conflict` for a stale `baseRevision`); a
 * method the mount point does not serve rejects with `method_not_found`.
 */
export type MountFrameCallHandler = (
  method: MountFrameMethod,
  params: unknown
) => Promise<unknown>

const MountFrameCallsContext = createContext<MountFrameCallHandler | null>(null)

/** Gives the frame panels below it `handler` for the mount calls. */
export function MountFrameCallsProvider({
  handler,
  children,
}: {
  handler: MountFrameCallHandler
  children: ReactNode
}) {
  return (
    <MountFrameCallsContext.Provider value={handler}>
      {children}
    </MountFrameCallsContext.Provider>
  )
}

/** The mount point's handler for the frame being hosted, if any. */
export function useMountFrameCalls(): MountFrameCallHandler | null {
  return useContext(MountFrameCallsContext)
}
