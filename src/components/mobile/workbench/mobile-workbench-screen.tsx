"use client"

import {
  WorkbenchRouteChromeActions,
  WorkbenchRoutePage,
  WorkbenchRouteStrip,
} from "@/components/workbench/workbench-content"

import type { MobilePageRoute, MobileView } from "../mobile-location"
import { useMobileNavigator } from "../mobile-navigator"
import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
  MobileWorkbenchBar,
} from "./mobile-workbench-bar"

type PageView = Extract<MobileView, { v: "page" }>

/**
 * A workbench page pushed on the phone (plan §6.7) — the repository panel,
 * token usage, usage limits, Harness, the canvas: the desktop's page, title
 * and corner buttons as they are, drawn for the address's route (the route
 * itself follows it — `MobileRouteBridge` — and may be asked elsewhere for a
 * moment without the page going). An extension's page may outlive its
 * screen: `MobileExtensionHost` draws it.
 */
export function MobileWorkbenchScreen({ view }: { view: PageView }) {
  return (
    <>
      <MobileWorkbenchPageBar route={view.route} />
      <div className="min-h-0 flex-1">
        <WorkbenchRoutePage routeId={view.route} />
      </div>
    </>
  )
}

/** The header of `route`'s page: ←, the page's title and its buttons. */
export function MobileWorkbenchPageBar({ route }: { route: MobilePageRoute }) {
  const nav = useMobileNavigator()
  return (
    <MobileWorkbenchBar
      onBack={nav.back}
      title={<WorkbenchRouteStrip hideBack routeId={route} />}
      actions={
        <WorkbenchRouteChromeActions
          routeId={route}
          buttonClassName={MOBILE_CHROME_BUTTON}
          iconClassName={MOBILE_CHROME_ICON}
        />
      }
    />
  )
}
