// Opening the conversation a tapped push notification names.
//
// The Shell hands the app `{type: "open-conversation", conversationId}` once
// it has checked the notification came from the Host this tunnel reaches. The
// app opens it the way the workspace opens any conversation — a tab in its
// folder — or, on a page without the workspace (settings, the commit window
// opened in place), loads the workspace with the deep link it already
// understands. A conversation that is gone (deleted, or never this Host's)
// opens the home page instead.

import type { DbConversationSummary } from "@/lib/types"

import { appNavigation } from "./open-app-path"

// A cold start forwards the tap as soon as the app says hello, long before
// the workspace has read its folders and tabs. Past this the workspace is not
// coming up on its own, and a fresh load with the deep link is the surer way.
const WORKSPACE_WAIT_MS = 30_000

/** The home page; it forwards to the workspace. */
const HOME_PATH = "/"

/** The workspace's deep link for one conversation (see DeepLinkBootstrap). */
export function conversationDeepLink(
  summary: Pick<DbConversationSummary, "id" | "folder_id" | "agent_type">
): string {
  const params = new URLSearchParams({
    folderId: String(summary.folder_id),
    conversationId: String(summary.id),
    agent: summary.agent_type,
  })
  return `/workspace?${params.toString()}`
}

/** Whether this document is (or is about to become) the workspace. */
function onWorkspacePage(): boolean {
  const path = window.location.pathname.replace(/\/+$/, "") || "/"
  return path === "/" || path === "/workspace"
}

async function findConversation(
  conversationId: number
): Promise<DbConversationSummary | null> {
  try {
    const { getFolderConversation } = await import("@/lib/api")
    // Only the summary is read; one turn is the smallest window there is.
    const detail = await getFolderConversation(conversationId, {
      tailTurns: 1,
    })
    return detail.summary
  } catch {
    // Deleted or unknown: the backend answers both with an error.
    return null
  }
}

/** Resolves once the workspace has read its folders and tabs and shows its
 *  workbench; `false` when that did not happen within `timeoutMs`. */
async function workspaceReady(timeoutMs: number): Promise<boolean> {
  const [
    { useWorkbenchRouteStore },
    { useTabStore },
    { useAppWorkspaceStore },
  ] = await Promise.all([
    import("@/stores/workbench-route-store"),
    import("@/stores/tab-store"),
    import("@/stores/app-workspace-store"),
  ])
  const ready = () =>
    useWorkbenchRouteStore.getState().route !== null &&
    useTabStore.getState().tabsHydrated &&
    useAppWorkspaceStore.getState().foldersHydrated
  if (ready()) return true

  return new Promise<boolean>((resolve) => {
    let settled = false
    const unsubscribers: (() => void)[] = []
    const finish = (value: boolean) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      for (const unsubscribe of unsubscribers) unsubscribe()
      resolve(value)
    }
    const check = () => {
      if (ready()) finish(true)
    }
    const timer = setTimeout(() => finish(false), timeoutMs)
    unsubscribers.push(
      useWorkbenchRouteStore.subscribe(check),
      useTabStore.subscribe(check),
      useAppWorkspaceStore.subscribe(check)
    )
    // A change between the first check and the subscriptions is not missed.
    check()
  })
}

async function openNow(conversationId: number): Promise<void> {
  const summary = await findConversation(conversationId)

  if (!onWorkspacePage()) {
    appNavigation.assign(summary ? conversationDeepLink(summary) : HOME_PATH)
    return
  }
  // Already on the home page.
  if (!summary) return

  if (!(await workspaceReady(WORKSPACE_WAIT_MS))) {
    appNavigation.assign(conversationDeepLink(summary))
    return
  }

  // Loaded on use, as the other openers outside the tab provider do: the
  // stores pull in the whole workspace, which this module's importers (the
  // root layout) do not need otherwise.
  const { useAppWorkspaceStore } = await import("@/stores/app-workspace-store")
  const workspace = useAppWorkspaceStore.getState()
  if (!workspace.folders.some((folder) => folder.id === summary.folder_id)) {
    // The tab needs its folder in the workspace.
    await workspace.addFolderToWorkspaceById(summary.folder_id)
  }
  const [{ useTabStore }, { useWorkbenchRouteStore }] = await Promise.all([
    import("@/stores/tab-store"),
    import("@/stores/workbench-route-store"),
  ])
  // Brought to the front explicitly, as the deep-link and focus openers do:
  // the route follows a newly activated tab, but the tab may already be the
  // active one behind another view (the assistants, the automations).
  useWorkbenchRouteStore.getState().openConversations?.()
  useTabStore
    .getState()
    .openTab(summary.folder_id, summary.id, summary.agent_type, true)
}

// One at a time and in order: opening can wait on the workspace or a folder
// load, and the tap that came last must end up in front.
let queue: Promise<void> = Promise.resolve()

/** Open the conversation a notification named; never rejects. */
export function openConversationFromShell(
  conversationId: number
): Promise<void> {
  const run = queue
    .then(() => openNow(conversationId))
    .catch((err: unknown) => {
      console.warn("[relay] opening a notified conversation failed:", err)
    })
  queue = run
  return run
}
