"use client"

import { useEffect } from "react"

import {
  WorkbenchRouteChromeActions,
  WorkbenchRoutePage,
  WorkbenchRouteStrip,
} from "@/components/workbench/workbench-content"
import { useExtensionsStore } from "@/stores/extensions-store"

import type { MobileView } from "../mobile-location"
import { useMobileNavigator } from "../mobile-navigator"
import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
  MobileWorkbenchBar,
} from "./mobile-workbench-bar"

type PageView = Extract<MobileView, { v: "page" }>

/**
 * A workbench page pushed on the phone (plan §6.7) — the repository panel,
 * token usage, usage limits, Harness, the canvas, an extension's page: the
 * desktop's page, title and corner buttons as they are, drawn for the
 * address's route (the route itself follows it — `MobileRouteBridge` — and
 * may be asked elsewhere for a moment without the page going). An
 * extension's page comes back from the address too (a reload).
 */
export function MobileWorkbenchScreen({ view }: { view: PageView }) {
  const nav = useMobileNavigator()
  const ext = view.route === "extension" ? view.ext : null
  useEffect(() => {
    if (ext === null) return
    if (useExtensionsStore.getState().pageTarget !== ext) {
      useExtensionsStore.getState().openPage(ext)
    }
  }, [ext])
  return (
    <>
      <MobileWorkbenchBar
        onBack={nav.back}
        title={<WorkbenchRouteStrip hideBack routeId={view.route} />}
        actions={
          <WorkbenchRouteChromeActions
            routeId={view.route}
            buttonClassName={MOBILE_CHROME_BUTTON}
            iconClassName={MOBILE_CHROME_ICON}
          />
        }
      />
      <div className="min-h-0 flex-1">
        <WorkbenchRoutePage routeId={view.route} />
      </div>
    </>
  )
}
