"use client"

import type { ReactNode } from "react"

import { MobileDetailPaneProvider } from "../mobile-detail-pane"
import { MobileWorkbenchBar } from "../workbench/mobile-workbench-bar"

/**
 * A Settings page's header on the phone: ← back and the page's (or its
 * drill-down's) name, with any buttons at the end. The screen draws it for
 * a page; a page that draws its own chrome (`ownsChrome`) uses it too, so
 * every Settings screen has the same header.
 *
 * `nested`: a level down inside a page (an agent's details, a message's
 * editor). Beside the tab's list (a split screen) a page's top level has
 * the list's switch where ← is; a level down, ← must stay the way back up.
 */
export function MobileSettingsBar({
  title,
  onBack,
  actions,
  nested = false,
}: {
  title: ReactNode
  onBack: () => void
  actions?: ReactNode
  nested?: boolean
}) {
  const bar = (
    <MobileWorkbenchBar
      onBack={onBack}
      actions={actions}
      title={
        <h1 className="truncate text-[0.9375rem] font-semibold leading-tight">
          {title}
        </h1>
      }
    />
  )
  return nested ? (
    <MobileDetailPaneProvider value={null}>{bar}</MobileDetailPaneProvider>
  ) : (
    bar
  )
}
