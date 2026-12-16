/**
 * The workbench's route, for code outside React (the presence heartbeat, the
 * relay's notification opener): which view fills this window's main region,
 * or `null` in a window with no workbench, and the way back to the
 * conversations. `WorkbenchRouteProvider` keeps both; nothing else writes
 * them.
 */

import { create } from "zustand"

import type { WorkbenchRouteId } from "@/contexts/workbench-route-context"

interface WorkbenchRouteState {
  route: WorkbenchRouteId | null
  /** The provider's `openConversations`, or `null` without a workbench. */
  openConversations: (() => void) | null
}

export const useWorkbenchRouteStore = create<WorkbenchRouteState>()(() => ({
  route: null,
  openConversations: null,
}))
