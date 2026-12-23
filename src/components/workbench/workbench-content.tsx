"use client"

import type { ComponentType } from "react"
import {
  useWorkbenchRoute,
  type WorkbenchRouteId,
} from "@/contexts/workbench-route-context"
import {
  AutomationsPage,
  AutomationsPageTitle,
} from "@/components/automations/automations-page"
import { CanvasPage, CanvasPageTitle } from "@/components/canvas/canvas-page"
import {
  ExtensionPage,
  ExtensionPageTitle,
} from "@/components/extensions/extension-page"
import { ExtensionChromeActions } from "@/components/extensions/page-actions"
import { ForgeChromeActions } from "@/components/forge/forge-chrome-actions"
import { ForgePage, ForgePageTitle } from "@/components/forge/forge-page"
import {
  PersonalAgentChromeActions,
  PersonalAgentPage,
  PersonalAgentPageTitle,
} from "@/components/personal-agent/personal-agent-page"
import { HarnessChromeActions } from "@/components/harness/harness-chrome-actions"
import {
  HarnessPage,
  HarnessPageTitle,
} from "@/components/harness/harness-page"
import { TasksChromeActions } from "@/components/tasks/tasks-chrome-actions"
import { TasksPage, TasksPageTitle } from "@/components/tasks/tasks-page"
import { WorkbenchTitleBackHidden } from "@/components/workbench/workbench-page-title"
import { TokenUsageChromeActions } from "@/components/token-usage/token-usage-chrome-actions"
import {
  TokenUsagePage,
  TokenUsagePageTitle,
} from "@/components/token-usage/token-usage-page"
import {
  UsageLimitsChromeActions,
  UsageLimitsPage,
  UsageLimitsPageTitle,
} from "@/components/usage-limits/usage-limits-page"

/**
 * Registry of full-page routes that take over the main content region. The
 * `"conversations"` route is the default workspace and is intentionally absent
 * here — it is the fallback rendered underneath. To add a new left-sidebar
 * route: extend WorkbenchRouteId, add an entry below, and add a SidebarNavButton
 * that calls `setRoute("<id>")`.
 */
const WORKBENCH_ROUTES: Partial<Record<WorkbenchRouteId, ComponentType>> = {
  personalAgent: PersonalAgentPage,
  automations: AutomationsPage,
  tasks: TasksPage,
  forge: ForgePage,
  tokenUsage: TokenUsagePage,
  usageLimits: UsageLimitsPage,
  canvas: CanvasPage,
  harness: HarnessPage,
  extension: ExtensionPage,
}

/** Optional per-route content for the window-chrome strip above the page
 *  (the h-10 band the fixed corner overlays sit on) — e.g. the page title. */
const WORKBENCH_ROUTE_STRIPS: Partial<Record<WorkbenchRouteId, ComponentType>> =
  {
    personalAgent: PersonalAgentPageTitle,
    automations: AutomationsPageTitle,
    tasks: TasksPageTitle,
    forge: ForgePageTitle,
    tokenUsage: TokenUsagePageTitle,
    usageLimits: UsageLimitsPageTitle,
    canvas: CanvasPageTitle,
    harness: HarnessPageTitle,
    extension: ExtensionPageTitle,
  }

/** What a chrome cluster hands its route's buttons: the host's own button
 *  metrics, so one component fits both the desktop overlay (`h-6`) and the
 *  mobile title bar (`h-8`) without knowing which it is in. */
export interface WorkbenchChromeActionsProps {
  buttonClassName: string
  iconClassName: string
}

/** Optional per-route buttons for the window's top-right chrome cluster, drawn
 *  to the LEFT of the settings gear. A full-page route hides the terminal and
 *  aux toggles (they act on the workspace it covers), so its own page-level
 *  controls take that space instead of crowding the page. */
const WORKBENCH_ROUTE_CHROME_ACTIONS: Partial<
  Record<WorkbenchRouteId, ComponentType<WorkbenchChromeActionsProps>>
> = {
  personalAgent: PersonalAgentChromeActions,
  forge: ForgeChromeActions,
  tasks: TasksChromeActions,
  harness: HarnessChromeActions,
  tokenUsage: TokenUsageChromeActions,
  usageLimits: UsageLimitsChromeActions,
  extension: ExtensionChromeActions,
}

/**
 * Renders the active non-conversation route page, or nothing when the
 * conversation workspace is active. The overlay (`./workbench-overlay`) lays
 * this over the (kept-mounted, hidden) conversation surface so live sessions
 * survive the swap. An extension's page is drawn by that host, not here
 * (`ExtensionPages`).
 */
export function WorkbenchRoutePage({
  routeId: shownRoute,
}: {
  /** Draw this route's page rather than the current route's: for a host
   *  that keeps the page on screen by itself (the phone's pushed screen). */
  routeId?: WorkbenchRouteId
} = {}) {
  const { routeId } = useWorkbenchRoute()
  const Page = WORKBENCH_ROUTES[shownRoute ?? routeId]
  return Page ? <Page /> : null
}

/** The active route's strip content (page title), or nothing. `hideBack`:
 *  without the title's way back to the conversations, for a host whose own
 *  back leaves the page (the phone's screens). */
export function WorkbenchRouteStrip({
  hideBack,
  routeId: shownRoute,
}: {
  hideBack?: boolean
  /** As `WorkbenchRoutePage`'s. */
  routeId?: WorkbenchRouteId
}) {
  const { routeId } = useWorkbenchRoute()
  const Strip = WORKBENCH_ROUTE_STRIPS[shownRoute ?? routeId]
  if (!Strip) return null
  return hideBack ? (
    <WorkbenchTitleBackHidden>
      <Strip />
    </WorkbenchTitleBackHidden>
  ) : (
    <Strip />
  )
}

/** The active route's chrome-cluster buttons, or nothing. Rendered by both
 *  chrome hosts (RightEdgeChrome on desktop, FolderTitleBar on mobile). */
export function WorkbenchRouteChromeActions({
  routeId: shownRoute,
  ...props
}: WorkbenchChromeActionsProps & {
  /** As `WorkbenchRoutePage`'s. */
  routeId?: WorkbenchRouteId
}) {
  const { routeId } = useWorkbenchRoute()
  const Actions = WORKBENCH_ROUTE_CHROME_ACTIONS[shownRoute ?? routeId]
  return Actions ? <Actions {...props} /> : null
}

/** Whether the active route contributes chrome-strip content — lets the host
 *  style the band (e.g. its bottom border) only when a title renders. */
export function useHasWorkbenchRouteStrip(): boolean {
  const { routeId } = useWorkbenchRoute()
  return WORKBENCH_ROUTE_STRIPS[routeId] != null
}
