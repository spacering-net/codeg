"use client"

import {
  useVisibleConversationLayout,
  useVisibleConversationTabs,
} from "@/stores/tab-store"
import { leafIds } from "@/lib/tab-group-layout"
import { useFolderTabsStore } from "@/stores/folder-tabs-store"
import { BrowserEvalConfirm } from "@/components/browser/browser-eval-confirm"
import { BrowserEventsBridge } from "@/components/browser/browser-events-bridge"
import { BrowserScreenshotMarkupHost } from "@/components/browser/browser-screenshot-markup"
import { BrowserServiceBridge } from "@/components/browser/browser-service-bridge"
import { BrowserTabsPersistence } from "@/components/browser/browser-tabs-persistence"
import { BrowserTabsSuspender } from "@/components/browser/browser-tabs-suspender"
import {
  Suspense,
  useMemo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react"
import type { ImperativePanelGroupHandle } from "react-resizable-panels"
import { FolderTitleBar } from "@/components/layout/folder-title-bar"
import { Sidebar } from "@/components/layout/sidebar"
import { WorkspaceDocumentTitle } from "@/components/layout/workspace-document-title"
import { StatusBar } from "@/components/layout/status-bar"
import {
  AppWorkspaceProvider,
  ConversationStatusEventBridge,
} from "@/contexts/app-workspace-context"
import { AssistantsSync } from "@/stores/assistants-store"
import { ExtensionsSync } from "@/stores/extensions-store"
import { ConversationTagsSync } from "@/stores/conversation-tags-store"
import { ConversationTagsManagerHost } from "@/components/conversations/conversation-tags-manager"
import { TaskProvider } from "@/contexts/task-context"
import { AlertProvider } from "@/contexts/alert-context"
import {
  AcpConnectionsProvider,
  useAcpActions,
} from "@/contexts/acp-connections-context"
import { DelegationProvider } from "@/contexts/delegation-context"
import { ConversationRuntimeProvider } from "@/contexts/conversation-runtime-context"
import { TabProvider, useTabStore } from "@/contexts/tab-context"
import { SidebarProvider, useSidebarContext } from "@/contexts/sidebar-context"
import { SearchDialogProvider } from "@/contexts/search-dialog-context"
import { AutomationsViewProvider } from "@/contexts/automations-view-context"
import { HarnessViewHost } from "@/components/harness/harness-view-host"
import { HarnessUpdatesSync } from "@/lib/harness/use-harness-updates"
import { TasksViewProvider } from "@/contexts/tasks-view-context"
import { GuideDraftRescue } from "@/components/tasks/task-guide-draft-rescue"
import { PersonalAgentProvider } from "@/contexts/personal-agent-context"
import { PersonalAgentViewScope } from "@/components/personal-agent/view-scope"
import { TaskFromMessageHost } from "@/components/tasks/task-from-message-host"
import {
  WorkbenchRouteProvider,
  useWorkbenchRoute,
} from "@/contexts/workbench-route-context"
import {
  WorkbenchRoutePage,
  WorkbenchRouteStrip,
  WorkbenchRouteTrail,
  useHasWorkbenchRouteStrip,
} from "@/components/workbench/workbench-content"
import {
  AuxPanelProvider,
  useAuxPanelContext,
} from "@/contexts/aux-panel-context"
import {
  TerminalProvider,
  useTerminalContext,
} from "@/contexts/terminal-context"
import { GitCredentialProvider } from "@/contexts/git-credential-context"
import {
  WorkspaceProvider,
  useWorkspaceActions,
  useWorkspaceView,
} from "@/contexts/workspace-context"
import { RemoteConnectionGate } from "@/contexts/remote-connection-context"
import { UpdateProvider } from "@/components/providers/update-provider"
import { useWorkspaceBackground, useZoomLevel } from "@/hooks/use-appearance"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { FILL_MODE_STYLE } from "@/lib/workspace-background"
import { TabBar } from "@/components/tabs/tab-bar"
import { TerminalPanel } from "@/components/terminal/terminal-panel"
import { AuxPanel } from "@/components/layout/aux-panel"
import { ChromeReserve } from "@/components/layout/chrome-reserve"
import { LeftEdgeChrome } from "@/components/layout/left-edge-chrome"
import { RightEdgeChrome } from "@/components/layout/right-edge-chrome"
import { WorkspaceChromeController } from "@/components/layout/workspace-chrome-controller"
import { MobileWorkspacePanes } from "@/components/layout/mobile-workspace-panes"
import { WindowControls } from "@/components/layout/window-controls"
import { FileWorkspaceTabBar } from "@/components/files/file-workspace-tab-bar"
import { FileWorkspaceHeader } from "@/components/files/file-workspace-header"
import { FileWorkspacePanel } from "@/components/files/file-workspace-panel"
import { ExternalConflictDialog } from "@/components/files/external-conflict-dialog"
import { AppToaster } from "@/components/ui/app-toaster"
import {
  DeepLinkBootstrap,
  PetFocusBridge,
} from "@/components/workspace/deep-link-bootstrap"
import { HarnessLinkBootstrap } from "@/components/workspace/harness-link-bootstrap"
import { ExtensionUiEvents } from "@/components/extensions/ui-events"
import { CommandPaletteHost } from "@/components/extensions/command-palette"
import { WorkspaceOpenFolderListener } from "@/components/workspace/workspace-open-folder-listener"
import { WorkbenchRouteConversationSync } from "@/components/workspace/workbench-route-conversation-sync"
import { PersonalAgentOpenBridge } from "@/components/personal-agent/open-bridge"
import { WorkspaceRestoreNotices } from "@/components/workspace/workspace-restore-notices"
import { HeavyPluginsWarmup } from "@/components/ai-elements/heavy-plugins-warmup"
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"
import { cn } from "@/lib/utils"
import { isDesktop } from "@/lib/platform"
import {
  WINDOW_CAPTION_WIDTH,
  leftChromeReserve,
  rightChromeReserve,
} from "@/lib/window-chrome"
import {
  ExtensionAuxOverhangProvider,
  useExtensionWorkspaceActionsAuxOverhang,
  useExtensionWorkspaceActionsAuxOverhangFor,
  useExtensionWorkspaceActionsWidth,
} from "@/components/extensions/mounts/workspace-actions"
import { useIsMobile } from "@/hooks/use-mobile"
import { usePlatform } from "@/hooks/use-platform"
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"

const TOAST_DURATION_MS = 15000
const WORKSPACE_PANEL_GROUP_ID = "workspace-panel-group"
const WORKSPACE_CONVERSATION_PANEL_ID = "workspace-conversation-panel"
const WORKSPACE_FILES_PANEL_ID = "workspace-files-panel"
const FOLDER_SHELL_GROUP_ID = "folder-shell-group"
const FOLDER_SHELL_LEFT_PANEL_ID = "folder-shell-left-panel"
const FOLDER_SHELL_MAIN_PANEL_ID = "folder-shell-main-panel"
const FOLDER_SHELL_RIGHT_PANEL_ID = "folder-shell-right-panel"
const FOLDER_MAIN_GROUP_ID = "folder-main-group"
const FOLDER_MAIN_WORKSPACE_PANEL_ID = "folder-main-workspace-panel"
const FOLDER_MAIN_TERMINAL_PANEL_ID = "folder-main-terminal-panel"
const DEFAULT_FUSION_LAYOUT: [number, number] = [56, 44]
const MIN_CENTER_WIDTH_PX = 420
const MIN_WORKSPACE_HEIGHT_PX = 220
const LAYOUT_EPSILON = 0.25
// Skip-check for re-applying a pixel-derived layout to the library. The
// columns on screen are pinned in px (see sidebarPanelStyle), but the
// library's percent layout is the base a handle drag (or arrow key) starts
// from, so it has to track those px to well under a pixel: with
// LAYOUT_EPSILON (0.25% ≈ 3.6px at 1440px) here, small resize steps were
// skipped until they added up, and the next drag started that far off the
// divider on screen.
const PIXEL_LAYOUT_EPSILON = 0.01
// Slide duration for panel show/hide; must match the CSS transitions on
// `.panel-slide-animating > [data-panel]` and on the top strips' corner
// reserves (`.chrome-reserve`) in globals.css — pinned together by
// chrome-reserve-slide-source.test.ts. The transition class
// is held a touch past this so the animation finishes before it's removed
// (removing it mid-transition would snap the final pixels).
const PANEL_SLIDE_MS = 240
const PANEL_SLIDE_CLEANUP_MS = PANEL_SLIDE_MS + 60

function TabKeysSync() {
  const tabs = useTabStore((s) => s.tabs)
  const { registerOpenTabKeys } = useAcpActions()
  const keys = useMemo(() => new Set(tabs.map((t) => t.id)), [tabs])
  useEffect(() => {
    registerOpenTabKeys(keys)
  }, [keys, registerOpenTabKeys])
  return null
}

function isSameLayout(
  a: number[],
  b: number[],
  epsilon: number = LAYOUT_EPSILON
): boolean {
  if (a.length !== b.length) return false
  return a.every((value, index) => Math.abs(value - b[index]) <= epsilon)
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value))
}

function toPercent(pixels: number, totalPixels: number): number {
  if (totalPixels <= 0) return 0
  return (pixels / totalPixels) * 100
}

function resolvePanelSizeRange(
  minPixels: number,
  maxPixels: number,
  totalPixels: number
): { minSize: number; maxSize: number } {
  const safeTotal = totalPixels > 0 ? totalPixels : 1
  const minSize = clamp(toPercent(minPixels, safeTotal), 0, 100)
  const maxSize = clamp(toPercent(maxPixels, safeTotal), minSize, 100)
  return { minSize, maxSize }
}

/**
 * Returns `true` for a brief window after `open` flips, so the caller can add
 * the `.panel-slide-animating` class that animates the panel resize (a "push"
 * slide) on explicit show/hide toggles only — never on the initial mount, on
 * localStorage hydration, or during resize-handle drags. The first settled
 * `open` value (once `ready`) establishes a baseline without animating.
 *
 * The toggle is detected during render (React's sanctioned "adjust state when a
 * prop changes" pattern) rather than in an effect: turning the class on in the
 * render that observes the flip lands it in the same commit as the panel
 * resize, so the browser has the transition in place before the panel's
 * `flex-basis` (or `flex-grow`) changes. Turn-off is deferred to a timer keyed
 * on a per-toggle sequence, so a fresh toggle mid-slide re-arms the timer
 * instead of inheriting the old one.
 */
function usePanelSlideOnToggle(open: boolean, ready: boolean): boolean {
  const [animating, setAnimating] = useState(false)
  const [slideSeq, setSlideSeq] = useState(0)
  const [prevOpen, setPrevOpen] = useState<boolean | null>(null)

  if (ready) {
    if (prevOpen === null) {
      // Adopt the hydrated value as the baseline without animating.
      setPrevOpen(open)
    } else if (prevOpen !== open) {
      setPrevOpen(open)
      setAnimating(true)
      setSlideSeq((seq) => seq + 1)
    }
  }

  useEffect(() => {
    if (slideSeq === 0) return
    const timer = setTimeout(() => setAnimating(false), PANEL_SLIDE_CLEANUP_MS)
    return () => clearTimeout(timer)
  }, [slideSeq])

  return animating
}

/**
 * The conversation surface while a full-page workbench route covers it: kept
 * MOUNTED (so background conversations keep streaming) and merely stopped from
 * painting.
 *
 * `inert` drops it from the tab order; `invisible` (visibility, not display —
 * keeps mount/layout/scroll) stops it painting, because with a workspace
 * background image the route overlay's ws-surface is translucent and the
 * conversation would ghost through it. `conversation-tab-hidden` hardens that
 * hidden subtree (see globals.css): it kills the subtree's transitions so
 * visibility flips instantly (transition-all ghosts) and re-hides the
 * descendants that declare `visibility: visible` themselves — Monaco's diff
 * panes do, which is why an open git-diff file tab used to show through the
 * tasks / automations / token-usage pages.
 *
 * The fourth part is `OverlayHostHiddenProvider`, and it is the reason this is
 * one component instead of the three lines it used to be in each shell. None
 * of the above reaches a layer that PORTALS out of this subtree, and the
 * session-viewer drawers do exactly that (to the body) — so a sub-agent
 * transcript opened from a conversation went on painting over the tasks board.
 * Keeping the flag welded to the class and the `inert` is what stops the next
 * hidden subtree from reintroducing that.
 */
function KeptMountedSurface({
  hidden,
  children,
}: {
  hidden: boolean
  children: React.ReactNode
}) {
  return (
    <OverlayHostHiddenProvider hidden={hidden}>
      <div
        className={cn(
          "h-full min-h-0",
          hidden && "conversation-tab-hidden invisible"
        )}
        inert={hidden || undefined}
      >
        {children}
      </div>
    </OverlayHostHiddenProvider>
  )
}

function WorkspaceContent({ children }: { children: React.ReactNode }) {
  const { mode, filesMaximized, conversationMaximized } = useWorkspaceView()
  const { setActivePane } = useWorkspaceActions()
  const panelGroupRef = useRef<ImperativePanelGroupHandle | null>(null)
  const fusionLayoutRef = useRef<[number, number]>(DEFAULT_FUSION_LAYOUT)
  const desiredLayoutRef = useRef<[number, number]>(DEFAULT_FUSION_LAYOUT)
  const appliedLayoutRef = useRef<[number, number] | null>(null)

  const markConversationActive = useCallback(() => {
    if (mode !== "fusion" || filesMaximized) return
    setActivePane("conversation")
  }, [mode, filesMaximized, setActivePane])

  const markFileActive = useCallback(() => {
    if (mode !== "fusion" || conversationMaximized) return
    setActivePane("files")
  }, [mode, conversationMaximized, setActivePane])

  const applyLayout = useCallback((layout: [number, number]) => {
    desiredLayoutRef.current = layout
    if (
      appliedLayoutRef.current &&
      isSameLayout(appliedLayoutRef.current, layout)
    ) {
      return
    }

    const panelGroup = panelGroupRef.current
    if (!panelGroup) return

    try {
      panelGroup.setLayout(layout)
      appliedLayoutRef.current = layout
    } catch {
      /* retry via onLayout */
    }
  }, [])

  useEffect(() => {
    if (mode === "fusion") {
      applyLayout(fusionLayoutRef.current)
    }
  }, [applyLayout, mode])

  const handleLayout = useCallback(
    (layout: number[]) => {
      if (layout.length !== 2) return

      const normalizedLayout: [number, number] = [layout[0], layout[1]]
      appliedLayoutRef.current = normalizedLayout

      const desired = desiredLayoutRef.current
      if (mode !== "fusion" && !isSameLayout(normalizedLayout, desired)) {
        applyLayout(desired)
        return
      }

      if (mode !== "fusion") return

      const [conversationSize, fileSize] = normalizedLayout
      if (conversationSize <= 0 || fileSize <= 0) return
      fusionLayoutRef.current = [conversationSize, fileSize]
    },
    [applyLayout, mode]
  )

  const { isConversations } = useWorkbenchRoute()
  const hasRouteStrip = useHasWorkbenchRouteStrip()
  const { isOpen: sidebarOpen } = useSidebarContext()
  const { isOpen: auxOpen } = useAuxPanelContext()
  const { isMac, isWindows, isLinux } = usePlatform()
  const { zoomLevel } = useZoomLevel()
  // Extension workspace buttons widen the right chrome (extensions plan §8.5).
  const extensionActionsWidth = useExtensionWorkspaceActionsWidth()
  // What of them reaches past an open aux panel's left edge.
  const extensionAuxOverhang = useExtensionWorkspaceActionsAuxOverhang()
  const hasConvTabs = useVisibleConversationTabs().length > 0
  // Tabs following the folder keep the strip (and its "+") for an empty one.
  const tabsFollowFolder = useFolderTabsStore((s) => s.enabled)
  const showConvStrip = hasConvTabs || tabsFollowFolder
  const isConvSplit = leafIds(useVisibleConversationLayout()).length > 1
  const winLinuxControls = isDesktop() && (isWindows || isLinux)
  // The window chrome (toggle/search left, terminal/aux/settings right) now
  // lives in fixed corner overlays (see FolderLayoutShell) that never move on
  // panel toggles. Each edge column just reserves the overlay's width so its
  // tabs never render underneath. The reserve scales with the app zoom so it
  // tracks the rem-sized overlay buttons (which grow with zoom).
  const leftReserve = leftChromeReserve(isMac && isDesktop(), zoomLevel)
  const rightReserve = rightChromeReserve(
    winLinuxControls,
    zoomLevel,
    extensionActionsWidth
  )
  // A corner needs reserving only while no side panel covers it, and that
  // width slides in and out with the panel's own toggle (ChromeReserve).
  const leftCornerWidth = sidebarOpen ? 0 : leftReserve
  const rightCornerWidth = auxOpen ? extensionAuxOverhang : rightReserve
  // The conversation column covers the whole middle area, the file column
  // hidden under it: there is no file column (conversation mode), or the
  // conversation is maximized over it.
  const conversationFillsArea = mode === "conversation" || conversationMaximized
  // WHICH column holds a corner is structural instead: the right one is the
  // file column's in fusion, else the conversation column's; maximizing files
  // overlays the whole middle area, so the file column then holds the LEFT one
  // too (normally that's the conversation column's job), and maximizing the
  // conversation hands the RIGHT one to the conversation column the same way
  // (the covered file column keeps its own, unseen, just as the covered
  // conversation column keeps its left one). Those switches snap the layout,
  // so they decide whether a reserve is MOUNTED — a mounted one would keep
  // animating after its column had moved (picking a nested file in search
  // opens the aux panel and the first file tab within one slide), and a fresh
  // mount starts at its final width.
  const convHoldsRight = conversationFillsArea
  const fileHoldsRight = mode === "fusion"
  const fileHoldsLeft = filesMaximized

  return (
    <div className="relative h-full min-h-0 overflow-hidden">
      <KeptMountedSurface hidden={!isConversations}>
        <ResizablePanelGroup
          id={WORKSPACE_PANEL_GROUP_ID}
          ref={panelGroupRef}
          direction="horizontal"
          onLayout={handleLayout}
        >
          <ResizablePanel
            id={WORKSPACE_CONVERSATION_PANEL_ID}
            order={1}
            defaultSize={56}
            minSize={mode === "fusion" ? 25 : 0}
          >
            {/* Conversations live in here, so a session viewer opened from one
                portals to the body and escapes the hiding below — same reason
                `KeptMountedSurface` carries this flag. */}
            <OverlayHostHiddenProvider hidden={filesMaximized}>
              <section
                className={cn(
                  "flex h-full min-h-0 flex-col overflow-hidden",
                  // Over the whole area — the same overlay for conversation
                  // mode and for a maximized conversation, so maximizing
                  // resizes nothing in the file column underneath (its
                  // editors and pages keep their size and state).
                  conversationFillsArea &&
                    "absolute inset-0 z-30 bg-background ws-transparent-bg",
                  // Covered by the files-maximized overlay: stop painting so it
                  // can't show through the now-translucent overlay. `invisible`
                  // (visibility:hidden), not display:none, keeps mount + box size
                  // intact so the stick-to-bottom scroll doesn't reset;
                  // conversation-tab-hidden is the shared hardening for a hidden
                  // keep-alive subtree (kills its transitions, and re-hides the
                  // descendants that declare `visibility: visible` themselves).
                  filesMaximized && "conversation-tab-hidden invisible"
                )}
                inert={filesMaximized || undefined}
              >
                {/* Conversation column top bar (UNSPLIT only): the tab strip,
                  plus a left reserve (this column always holds the window's
                  left corner; it is 0 wide while the sidebar covers it) and a
                  right reserve (mounted only while this column is the window's
                  right edge — conversation mode, or maximized over the file
                  column; 0 wide while the aux panel
                  covers it) for the fixed corner overlays — both slide with
                  their panel's toggle (ChromeReserve). The detail header +
                  tiles render inside {children}, directly below. `bg-muted`
                  shades the strip like a browser tab bar (matching the bottom
                  StatusBar) — the active tab (bg-background) reads as a white
                  tab seated on it, with reverse bottom corners. With a
                  workspace background image on,
                  the strip + every tab go transparent (reveal the image); a
                  hairline bottom border (ws-strip-line) runs under the reserves
                  and inactive tabs while the active tab omits it and the border
                  arches over its top (the active browser-tab-item's `::after`)
                  instead. While SPLIT this row disappears entirely (no blank
                  drag strip above the shells): each group shell hosts its own
                  strip whose tail spacer is a window-drag region, and the
                  TOP-edge strips re-create the corner reserves themselves (see
                  SplitStripCornerReserve in conversation-detail-panel). */}
                {!isConvSplit && (
                  <div className="flex h-10 shrink-0 items-stretch bg-muted ws-transparent-bg">
                    <ChromeReserve width={leftCornerWidth} />
                    <div className="flex min-w-0 flex-1 items-stretch">
                      {showConvStrip ? (
                        // The unsplit strip IS the column's top-right strip,
                        // so it carries the maximize/restore button.
                        <TabBar maximizeControl />
                      ) : (
                        // No tabs → TabBar renders null; keep a drag region so
                        // the title bar can still move the window.
                        <div
                          data-tauri-drag-region
                          className="h-full min-w-0 flex-1 ws-strip-line"
                        />
                      )}
                    </div>
                    {convHoldsRight && (
                      <ChromeReserve width={rightCornerWidth} />
                    )}
                  </div>
                )}
                {/* Pane activation lives on the CONTENT, not the top bar: clicking
                  edge chrome (terminal/settings/toggles) or grabbing a drag
                  region stays pane-neutral so it never hijacks close-tab /
                  next-tab routing. Tabs self-activate via switchTab. Neither
                  handler fires for a click inside an iframe or a native page;
                  `data-workspace-pane` is how ⌘W pressed there finds its pane
                  (see `menu-close-shortcut`). */}
                <div
                  className="relative flex-1 min-h-0 overflow-hidden"
                  data-workspace-pane="conversation"
                  onPointerDownCapture={markConversationActive}
                  onFocusCapture={markConversationActive}
                >
                  {children}
                </div>
              </section>
            </OverlayHostHiddenProvider>
          </ResizablePanel>
          {/* The divider only belongs to a real two-column split. In conversation
              mode the column overlays the whole area, so the handle collapses to
              zero width. While either column is MAXIMIZED it must go too: that
              overlay is translucent under a workspace background image, so the
              handle's 1px `bg-border` line stayed visible straight through it —
              a stray vertical divider running down the maximized column and on
              through the editor / diff canvas or transcript below. There it
              only turns invisible (no `w-0`): dropping its width would resize
              the covered column — the conversation panel's stick-to-bottom
              scroll resets, the file column's editors and pages re-lay out —
              the very thing the overlay approach avoids. */}
          <ResizableHandle
            withHandle
            disabled={
              mode !== "fusion" || filesMaximized || conversationMaximized
            }
            className={cn(
              mode !== "fusion" &&
                "pointer-events-none w-0 opacity-0 after:w-0",
              mode === "fusion" &&
                (filesMaximized || conversationMaximized) &&
                "pointer-events-none invisible"
            )}
          />
          <ResizablePanel
            id={WORKSPACE_FILES_PANEL_ID}
            order={2}
            defaultSize={44}
            minSize={mode === "fusion" ? 20 : 0}
          >
            {/* When maximized, overlay the file section across the entire
                workspace area instead of resizing the conversation panel — that
                would fire ResizeObserver on the conversation's stick-to-bottom
                scroll container and reset its position.
                The `absolute inset-0` resolves to the outer `relative` wrapper
                (the static `h-full` wrapper here is skipped), not the Panel
                root. This depends on react-resizable-panels keeping the Panel
                root at `position: static`; if a future version sets
                `position: relative` there, this overlay (and the mirrored
                `conversationFillsArea` overlay above) would clip to the
                Panel's allocated slice and need to be lifted outside the panel
                group.
                While the conversation overlay covers this column it is the
                mirror of the conversation column under the files overlay, and
                gets the same four parts (see `KeptMountedSurface`). The flag
                matters most here for the built-in browser: a page is a native
                view painted above the whole DOM, out of reach of any CSS, so
                its host has to take it off screen — and this flag tells it so
                directly, without leaning on the engine reporting the
                placeholder's CSS visibility. */}
            <OverlayHostHiddenProvider hidden={conversationFillsArea}>
              <section
                className={cn(
                  "flex h-full min-h-0 flex-col overflow-hidden",
                  filesMaximized &&
                    "absolute inset-0 z-30 bg-background ws-transparent-bg",
                  // Covered by the conversation overlay (conversation mode, or a
                  // maximized conversation): hide from paint (keep mount +
                  // layout) so it can't show through the translucent overlay.
                  // conversation-tab-hidden goes with it — an open git-diff tab
                  // lives in this column and Monaco's diff panes set their own
                  // inline `visibility: visible` (see globals.css), so
                  // `invisible` alone leaves them painting.
                  conversationFillsArea && "conversation-tab-hidden invisible"
                )}
                aria-hidden={conversationFillsArea}
                inert={conversationFillsArea || undefined}
              >
                {/* File column top bar: the file tab strip + a right reserve for
                    the fixed corner overlay (mounted in fusion, when this column
                    is the window's right edge; 0 wide while the aux panel covers
                    it) and, while files are maximized, a left one (0 wide while
                    the sidebar covers it). Per-file actions live in
                    FileWorkspaceHeader below, above every FileWorkspacePanel
                    render branch. `bg-muted` shades the strip like a browser tab
                    bar (matches the conversation column and the bottom
                    StatusBar). With a workspace background image on, the
                    strip + every tab go transparent (reveal the image) and a
                    hairline bottom border (ws-strip-line) sits under the reserves
                    and inactive tabs, arching over the active tab (the active
                    browser-tab-item's `::after`) — same as the conversation column. */}
                <div className="flex h-10 shrink-0 items-stretch bg-muted ws-transparent-bg">
                  {fileHoldsLeft && <ChromeReserve width={leftCornerWidth} />}
                  <div className="flex min-w-0 flex-1 items-stretch">
                    <FileWorkspaceTabBar />
                  </div>
                  {fileHoldsRight && <ChromeReserve width={rightCornerWidth} />}
                </div>
                {/* Pane activation on the file content + its detail header, not
                    the top bar (see the conversation section). */}
                <div
                  className="flex min-h-0 flex-1 flex-col overflow-hidden"
                  data-workspace-pane="files"
                  onPointerDownCapture={markFileActive}
                  onFocusCapture={markFileActive}
                >
                  <FileWorkspaceHeader />
                  <div className="flex-1 min-h-0 overflow-hidden">
                    <FileWorkspacePanel />
                  </div>
                </div>
              </section>
            </OverlayHostHiddenProvider>
          </ResizablePanel>
        </ResizablePanelGroup>
      </KeptMountedSurface>
      {!isConversations ? (
        // `bg-background ws-transparent-bg` matches the conversation surface
        // exactly: opaque background normally, fully transparent (image shows
        // through, no frost) with a workspace background image on — the
        // conversation beneath is `invisible` so nothing else paints through.
        <div className="absolute inset-0 z-40 flex flex-col bg-background ws-transparent-bg">
          {/* Window-chrome strip: reserves the fixed corner overlays' h-10
              band, hosts the active route's title on the left, and gives the
              rest of the row to the route's own trail — its tabs, laid out as
              a session lays out its file column's strip, or a plain drag region
              when the route has no trail. One flexible element owns the middle;
              a drag region beside the chips would leave the tabs a fixed,
              content-sized block instead of the row they sit in. With a title
              present it closes with the sidebar-header hairline (ws-chrome-border
              keeps it legible over a background image) — which is why its left
              reserve, sliding with the sidebar like the tab strips' do, draws
              no strip hairline of its own. */}
          <div
            className={cn(
              "flex h-10 shrink-0 items-stretch",
              hasRouteStrip && "border-b border-border/50 ws-chrome-border"
            )}
          >
            <ChromeReserve width={leftCornerWidth} line={false} />
            <WorkbenchRouteStrip />
            <WorkbenchRouteTrail />
          </div>
          <div className="min-h-0 flex-1">
            <WorkbenchRoutePage />
          </div>
        </div>
      ) : null}
    </div>
  )
}

function MobileWorkspaceContent({ children }: { children: React.ReactNode }) {
  const { mode, activePane } = useWorkspaceView()
  const { activateConversationPane } = useWorkspaceActions()
  const { isConversations } = useWorkbenchRoute()
  const hasRouteStrip = useHasWorkbenchRouteStrip()

  const showConversation =
    mode === "conversation" || activePane === "conversation"

  // The mobile file view is a pane swap, not a route: without a history entry
  // behind it, a back gesture falls straight through the /workspace navigation
  // and unloads the whole page (or exits the PWA). One pushed entry lets back
  // close the file view instead.
  useHistoryBackDismiss(
    isConversations && !showConversation,
    activateConversationPane
  )

  return (
    <div className="relative h-full min-h-0 overflow-hidden">
      <KeptMountedSurface hidden={!isConversations}>
        <MobileWorkspacePanes
          showConversation={showConversation}
          files={
            <>
              <FileWorkspaceHeader />
              <div className="flex-1 min-h-0 overflow-hidden">
                <FileWorkspacePanel />
              </div>
            </>
          }
        >
          {children}
        </MobileWorkspacePanes>
      </KeptMountedSurface>
      {!isConversations ? (
        // Same canvas as the desktop overlay: conversation-identical background
        // (opaque normally, transparent under a workspace background image).
        <div className="absolute inset-0 z-40 flex flex-col bg-background ws-transparent-bg">
          {hasRouteStrip ? (
            <div className="flex h-10 shrink-0 items-stretch border-b border-border/50 ws-chrome-border">
              <WorkbenchRouteStrip />
              <div className="min-w-0 flex-1" />
            </div>
          ) : null}
          <div className="min-h-0 flex-1">
            <WorkbenchRoutePage />
          </div>
        </div>
      ) : null}
    </div>
  )
}

function MobileFolderWorkspaceShell({
  children,
}: {
  children: React.ReactNode
}) {
  const {
    isOpen: sidebarOpen,
    restored: sidebarRestored,
    toggle: toggleSidebar,
  } = useSidebarContext()
  const {
    isOpen: auxOpen,
    restored: auxRestored,
    toggle: toggleAux,
    setOpen: setAuxOpen,
  } = useAuxPanelContext()
  const { isOpen: terminalOpen, toggle: toggleTerminal } = useTerminalContext()

  // A full-page route opened from inside the aux drawer — a work tab's "open
  // full page", a repository row's task chip — would otherwise land UNDER the
  // drawer, which on a phone covers nearly the whole screen. The desktop panel
  // collapses for a route by itself (see FolderWorkspaceShell); here the drawer
  // closes, and its toggle stays hidden until the conversations come back.
  const { isConversations } = useWorkbenchRoute()
  useEffect(() => {
    if (!isConversations) setAuxOpen(false)
  }, [isConversations, setAuxOpen])

  // Each of these drawers is a state toggle, not a route: without a history
  // entry behind them the back gesture falls through and unloads the whole
  // page. One pushed entry per open drawer lets back close the topmost one
  // (the entries stack in open order, so drawers open on top of each other
  // unwind top-down).
  useHistoryBackDismiss(sidebarRestored && sidebarOpen, toggleSidebar)
  useHistoryBackDismiss(auxRestored && auxOpen, toggleAux)
  useHistoryBackDismiss(terminalOpen, toggleTerminal)

  return (
    <div className="flex flex-1 min-h-0 overflow-hidden">
      {/* These three opt back into press-outside-to-close, against the app-wide
          drawer default. They are mobile NAVIGATION: each covers most of the
          screen and the strip of page left showing is the affordance for
          getting back to it — tapping there to dismiss is the platform habit,
          and there is nothing behind them a user would want to click *through*
          to while they are open. */}
      <Drawer
        open={sidebarRestored && sidebarOpen}
        onOpenChange={toggleSidebar}
        swipeDirection="left"
        disablePointerDismissal={false}
      >
        <DrawerContent
          showCloseButton={false}
          className="w-[85%] max-w-[22.5rem] p-0"
        >
          <DrawerTitle className="sr-only">Sidebar</DrawerTitle>
          <Sidebar />
        </DrawerContent>
      </Drawer>

      <main className="flex h-full min-h-0 w-full flex-col overflow-hidden">
        <MobileWorkspaceContent>{children}</MobileWorkspaceContent>
      </main>

      <Drawer
        open={auxRestored && auxOpen}
        onOpenChange={toggleAux}
        swipeDirection="right"
        disablePointerDismissal={false}
      >
        <DrawerContent
          showCloseButton={false}
          className="w-[85%] max-w-[22.5rem] p-0"
        >
          <DrawerTitle className="sr-only">Panel</DrawerTitle>
          <AuxPanel />
        </DrawerContent>
      </Drawer>

      <Drawer
        open={terminalOpen}
        onOpenChange={toggleTerminal}
        swipeDirection="down"
        disablePointerDismissal={false}
      >
        <DrawerContent showCloseButton={false} className="h-[95vh] p-0">
          <DrawerTitle className="sr-only">Terminal</DrawerTitle>
          <div className="h-full min-h-0 overflow-hidden">
            <TerminalPanel />
          </div>
        </DrawerContent>
      </Drawer>
    </div>
  )
}

function FolderWorkspaceShell({ children }: { children: React.ReactNode }) {
  const {
    isOpen: sidebarOpen,
    restored: sidebarRestored,
    width: sidebarWidth,
    minWidth: sidebarMinWidth,
    maxWidth: sidebarMaxWidth,
    setWidth: setSidebarWidth,
  } = useSidebarContext()
  const {
    isOpen: auxOpenRequested,
    restored: auxRestored,
    width: auxWidth,
    minWidth: auxMinWidth,
    maxWidth: auxMaxWidth,
    setWidth: setAuxWidth,
  } = useAuxPanelContext()
  const {
    isOpen: terminalOpenRequested,
    height: terminalHeight,
    minHeight: terminalMinHeight,
    maxHeight: terminalMaxHeight,
    setHeight: setTerminalHeight,
  } = useTerminalContext()
  // A full-page workbench route (tasks / automations) replaces only the CENTER
  // panel — the terminal sits below it and the aux panel beside it, both
  // outside the overlay. Their toggles are hidden on those routes
  // (RightEdgeChrome), so anything left open would be stranded on screen with
  // no way to close it. Collapse both for the duration; the contexts keep the
  // user's real open state (and the terminal keeps running), so switching back
  // to conversations restores exactly what was there.
  const { isConversations } = useWorkbenchRoute()
  const auxOpen = auxOpenRequested && isConversations
  const terminalOpen = terminalOpenRequested && isConversations

  // Animate the shell (horizontal) group while the sidebar/aux toggle and the
  // main (vertical) group while the terminal toggles, so the panes slide open
  // and closed instead of snapping. Gated on `restored` so hydrating the
  // persisted open/closed state on load doesn't animate. The terminal has no
  // persisted state (always starts closed), so it's always "ready".
  const sidebarAnimating = usePanelSlideOnToggle(sidebarOpen, sidebarRestored)
  const auxAnimating = usePanelSlideOnToggle(auxOpen, auxRestored)
  const terminalAnimating = usePanelSlideOnToggle(terminalOpen, true)
  const shellSlideAnimating = sidebarAnimating || auxAnimating

  const shellGroupRef = useRef<ImperativePanelGroupHandle | null>(null)
  const mainGroupRef = useRef<ImperativePanelGroupHandle | null>(null)
  const shellContainerRef = useRef<HTMLDivElement | null>(null)
  const mainContainerRef = useRef<HTMLDivElement | null>(null)

  const [shellWidth, setShellWidth] = useState(0)
  const [mainHeight, setMainHeight] = useState(0)
  // The panels split the width LEFT OVER by the dividers, not the container's:
  // an open divider is a fixed 1px flex item (a closed one is `w-0`), and the
  // panels' percentages are shares of the remainder. Converting px <-> percent
  // against the full container width left the side columns up to a pixel off
  // their requested width, by an amount that changes with every window width —
  // the divider crept sub-pixel on each resize step.
  const shellHandlesWidth = (sidebarOpen ? 1 : 0) + (auxOpen ? 1 : 0)
  const shellPanelsWidth =
    shellWidth > 0 ? Math.max(1, shellWidth - shellHandlesWidth) : 0
  const mainHandlesHeight = terminalOpen ? 1 : 0
  const mainPanelsHeight =
    mainHeight > 0 ? Math.max(1, mainHeight - mainHandlesHeight) : 0

  const shellDesiredLayoutRef = useRef<[number, number, number]>([0, 100, 0])
  const shellAppliedLayoutRef = useRef<[number, number, number] | null>(null)
  const mainDesiredLayoutRef = useRef<[number, number]>([100, 0])
  const mainAppliedLayoutRef = useRef<[number, number] | null>(null)

  // A window resize needs no JS to keep the panes in place: the side columns
  // and the terminal are sized in px through CSS (see the panel styles below)
  // and the center / workspace pane flexes. The container size is only tracked
  // to keep react-resizable-panels' percent layout and min/max in step (and to
  // shrink the side columns once the window is too narrow for them), so an
  // ordinary state update is enough: no frame depends on it being flushed
  // synchronously, and none has to wait for a re-render of the shell.
  //
  // Each container size is held twice: as last observed, and as last applied
  // to the library's layout (by the layout effects below). While the two
  // differ, a container resize is on its way to that layout effect, and the
  // onLayout calls in between (the library re-clamping the panels against the
  // new min/max percentages, then our own setLayout) aren't user resizes and
  // must not be persisted — the re-clamp reports through an onLayout still
  // holding the old container size. Comparing sizes, rather than raising a
  // flag in the observer for the layout effect to lower, also holds when two
  // observations cancel out before React renders: that render bails out with
  // no layout effect run, and a flag left raised would swallow every later
  // drag until the next resize.
  const shellWidthRef = useRef(0)
  const shellAppliedWidthRef = useRef(0)
  const mainHeightRef = useRef(0)
  const mainAppliedHeightRef = useRef(0)

  useEffect(() => {
    const container = shellContainerRef.current
    if (!container) return

    shellWidthRef.current = container.clientWidth
    setShellWidth(container.clientWidth)
    const observer = new ResizeObserver((entries) => {
      const next = entries[0]?.contentRect.width ?? container.clientWidth
      if (Math.abs(shellWidthRef.current - next) < 1) return
      shellWidthRef.current = next
      setShellWidth(next)
    })

    observer.observe(container)
    return () => {
      observer.disconnect()
    }
  }, [])

  useEffect(() => {
    const container = mainContainerRef.current
    if (!container) return

    mainHeightRef.current = container.clientHeight
    setMainHeight(container.clientHeight)
    const observer = new ResizeObserver((entries) => {
      const next = entries[0]?.contentRect.height ?? container.clientHeight
      if (Math.abs(mainHeightRef.current - next) < 1) return
      mainHeightRef.current = next
      setMainHeight(next)
    })

    observer.observe(container)
    return () => {
      observer.disconnect()
    }
  }, [])

  // The side columns' widths in px: the requested widths, scaled down together
  // when the window is too narrow to also leave MIN_CENTER_WIDTH_PX between —
  // but never below a column's own minimum. These px are what is drawn, and
  // the library clamps its own layout to the panels' minSize, so they have to
  // land where that clamp would: below it, a column renders narrower than its
  // content allows (the aux minimum on Windows/Linux is what keeps the
  // title-bar overlay off the center column), and the library's layout — the
  // base a handle drag starts from — sits tens of px away from the divider on
  // screen.
  const shellSides = useMemo(() => {
    const requestedLeft = sidebarOpen
      ? clamp(sidebarWidth, sidebarMinWidth, sidebarMaxWidth)
      : 0
    const requestedRight = auxOpen
      ? clamp(auxWidth, auxMinWidth, auxMaxWidth)
      : 0

    const totalWidth =
      shellPanelsWidth > 0
        ? shellPanelsWidth
        : requestedLeft + requestedRight + 960

    let left = requestedLeft
    let right = requestedRight

    const maxSideTotal = Math.max(0, totalWidth - MIN_CENTER_WIDTH_PX)
    const sideTotal = left + right
    if (sideTotal > maxSideTotal && sideTotal > 0) {
      const scale = maxSideTotal / sideTotal
      left *= scale
      right *= scale

      // Back up to each open column's minimum the way the library's clamp
      // does it (validatePanelGroupLayout): a panel raised to its minSize
      // takes the shortfall from the first panel in order that can spare it —
      // the sidebar, down to its own minimum, and then the center.
      let shortfall = 0
      if (sidebarOpen && left < sidebarMinWidth) {
        shortfall += sidebarMinWidth - left
        left = sidebarMinWidth
      }
      if (auxOpen && right < auxMinWidth) {
        shortfall += auxMinWidth - right
        right = auxMinWidth
      }
      if (sidebarOpen && shortfall > 0) {
        left -= Math.min(shortfall, left - sidebarMinWidth)
      }
    }

    return { left, right, totalWidth }
  }, [
    auxMaxWidth,
    auxMinWidth,
    auxOpen,
    auxWidth,
    shellPanelsWidth,
    sidebarMaxWidth,
    sidebarMinWidth,
    sidebarOpen,
    sidebarWidth,
  ])

  const buildShellLayout = useCallback((): [number, number, number] => {
    const { left, right, totalWidth } = shellSides
    const center = Math.max(1, totalWidth - left - right)
    const total = left + center + right

    return [(left / total) * 100, (center / total) * 100, (right / total) * 100]
  }, [shellSides])

  // The side panels are sized in px straight through CSS, overriding the
  // `flex-grow: <percent>` react-resizable-panels writes (a Panel's `style`
  // prop wins over its computed one), and the center — the only panel left
  // growing — takes whatever remains. That style is rounded to 3 significant
  // digits (`toPrecision(3)`, e.g. 20.83% → "20.8"): ~0.5px at 1440px wide, by
  // an error that changes with every window width, so a sidebar sized through
  // it wobbled on each resize step however precise the layout fed in. Pinned
  // in px, a window resize leaves the side columns alone and only the center
  // flexes. The library's layout is still kept in step (buildShellLayout) — it
  // drives handle drags and the min/max clamping, and a drag reaches these px
  // through handleShellLayout → setSidebarWidth / setAuxWidth.
  const sidebarPanelStyle = useMemo(
    () => ({ flexGrow: 0, flexShrink: 0, flexBasis: `${shellSides.left}px` }),
    [shellSides.left]
  )
  const auxPanelStyle = useMemo(
    () => ({ flexGrow: 0, flexShrink: 0, flexBasis: `${shellSides.right}px` }),
    [shellSides.right]
  )
  // How far the extensions' workspace buttons reach past the aux panel as
  // drawn: the middle column's right corner reserves it (extensions §8.5).
  const extensionAuxOverhang = useExtensionWorkspaceActionsAuxOverhangFor(
    auxOpen ? shellSides.right : null
  )

  // The terminal's height in px: the requested height, capped so the workspace
  // above keeps MIN_WORKSPACE_HEIGHT_PX — but, like the side columns, never
  // below the panel's own minimum, where the library's layout clamps it.
  const terminalSize = useMemo(() => {
    if (!terminalOpen) return { terminal: 0, totalHeight: 0 }

    const requestedTerminalHeight = clamp(
      terminalHeight,
      terminalMinHeight,
      terminalMaxHeight
    )
    const totalHeight =
      mainPanelsHeight > 0 ? mainPanelsHeight : requestedTerminalHeight + 640

    const maxTerminalHeight = Math.max(0, totalHeight - MIN_WORKSPACE_HEIGHT_PX)
    const terminal = Math.max(
      Math.min(requestedTerminalHeight, maxTerminalHeight),
      terminalMinHeight
    )
    return { terminal, totalHeight }
  }, [
    mainPanelsHeight,
    terminalHeight,
    terminalMaxHeight,
    terminalMinHeight,
    terminalOpen,
  ])

  const buildMainLayout = useCallback((): [number, number] => {
    if (!terminalOpen) {
      return [100, 0]
    }

    const { terminal, totalHeight } = terminalSize
    const workspace = Math.max(1, totalHeight - terminal)
    const total = workspace + terminal

    return [(workspace / total) * 100, (terminal / total) * 100]
  }, [terminalOpen, terminalSize])

  // Same px pinning as the side columns (see sidebarPanelStyle), so a window
  // height change leaves the terminal alone and only the workspace flexes.
  const terminalPanelStyle = useMemo(
    () => ({
      flexGrow: 0,
      flexShrink: 0,
      flexBasis: `${terminalSize.terminal}px`,
    }),
    [terminalSize.terminal]
  )

  const applyShellLayout = useCallback((layout: [number, number, number]) => {
    shellDesiredLayoutRef.current = layout
    if (
      shellAppliedLayoutRef.current &&
      isSameLayout(shellAppliedLayoutRef.current, layout, PIXEL_LAYOUT_EPSILON)
    ) {
      return
    }

    const shellGroup = shellGroupRef.current
    if (!shellGroup) return

    try {
      shellGroup.setLayout(layout)
      shellAppliedLayoutRef.current = layout
    } catch {
      /* retry via onLayout */
    }
  }, [])

  const applyMainLayout = useCallback((layout: [number, number]) => {
    mainDesiredLayoutRef.current = layout
    if (
      mainAppliedLayoutRef.current &&
      isSameLayout(mainAppliedLayoutRef.current, layout, PIXEL_LAYOUT_EPSILON)
    ) {
      return
    }

    const mainGroup = mainGroupRef.current
    if (!mainGroup) return

    try {
      mainGroup.setLayout(layout)
      mainAppliedLayoutRef.current = layout
    } catch {
      /* retry via onLayout */
    }
  }, [])

  // Layout effects so the library catches up in the same commit as the new
  // container size. Recording the size the layout was applied for, AFTER the
  // apply (whose own onLayout must still read as resize-caused), ends the
  // resize window (see the ResizeObserver note).
  useLayoutEffect(() => {
    applyShellLayout(buildShellLayout())
    shellAppliedWidthRef.current = shellWidth
  }, [applyShellLayout, buildShellLayout, shellWidth])

  useLayoutEffect(() => {
    applyMainLayout(buildMainLayout())
    mainAppliedHeightRef.current = mainHeight
  }, [applyMainLayout, buildMainLayout, mainHeight])

  const handleShellLayout = useCallback(
    (layout: number[]) => {
      if (layout.length !== 3) return

      const normalizedLayout: [number, number, number] = [
        layout[0],
        layout[1],
        layout[2],
      ]
      shellAppliedLayoutRef.current = normalizedLayout

      const desired = shellDesiredLayoutRef.current
      const shouldEnforceDesiredLayout =
        (!sidebarOpen && normalizedLayout[0] > LAYOUT_EPSILON) ||
        (!auxOpen && normalizedLayout[2] > LAYOUT_EPSILON)

      if (
        shouldEnforceDesiredLayout &&
        !isSameLayout(normalizedLayout, desired)
      ) {
        applyShellLayout(desired)
        return
      }

      if (
        shellWidthRef.current !== shellAppliedWidthRef.current ||
        shellPanelsWidth <= 0
      )
        return

      if (sidebarOpen) {
        const nextSidebarWidth = (normalizedLayout[0] / 100) * shellPanelsWidth
        const withinSidebarRange =
          nextSidebarWidth >= sidebarMinWidth - 1 &&
          nextSidebarWidth <= sidebarMaxWidth + 1
        if (
          withinSidebarRange &&
          Math.abs(nextSidebarWidth - sidebarWidth) >= 1
        ) {
          setSidebarWidth(nextSidebarWidth)
        }
      }

      if (auxOpen) {
        const nextAuxWidth = (normalizedLayout[2] / 100) * shellPanelsWidth
        const withinAuxRange =
          nextAuxWidth >= auxMinWidth - 1 && nextAuxWidth <= auxMaxWidth + 1
        if (withinAuxRange && Math.abs(nextAuxWidth - auxWidth) >= 1) {
          setAuxWidth(nextAuxWidth)
        }
      }
    },
    [
      applyShellLayout,
      auxMaxWidth,
      auxMinWidth,
      auxOpen,
      auxWidth,
      setAuxWidth,
      setSidebarWidth,
      shellPanelsWidth,
      sidebarMaxWidth,
      sidebarMinWidth,
      sidebarOpen,
      sidebarWidth,
    ]
  )

  const handleMainLayout = useCallback(
    (layout: number[]) => {
      if (layout.length !== 2) return

      const normalizedLayout: [number, number] = [layout[0], layout[1]]
      mainAppliedLayoutRef.current = normalizedLayout

      const desired = mainDesiredLayoutRef.current
      if (
        !terminalOpen &&
        normalizedLayout[1] > LAYOUT_EPSILON &&
        !isSameLayout(normalizedLayout, desired)
      ) {
        applyMainLayout(desired)
        return
      }

      if (
        !terminalOpen ||
        mainHeightRef.current !== mainAppliedHeightRef.current ||
        mainPanelsHeight <= 0
      )
        return

      const nextTerminalHeight = (normalizedLayout[1] / 100) * mainPanelsHeight
      const withinTerminalRange =
        nextTerminalHeight >= terminalMinHeight - 1 &&
        nextTerminalHeight <= terminalMaxHeight + 1
      if (
        withinTerminalRange &&
        Math.abs(nextTerminalHeight - terminalHeight) >= 1
      ) {
        setTerminalHeight(nextTerminalHeight)
      }
    },
    [
      applyMainLayout,
      mainPanelsHeight,
      setTerminalHeight,
      terminalHeight,
      terminalMaxHeight,
      terminalMinHeight,
      terminalOpen,
    ]
  )

  // The panes' contents as stable elements: the shell re-renders on every
  // container resize step (and on each drag step), and none of these read
  // anything from it — they take their state from context — so React bails
  // out of re-rendering their (large) subtrees instead of redoing the whole
  // workspace each frame.
  const sidebarElement = useMemo(() => <Sidebar />, [])
  const auxElement = useMemo(() => <AuxPanel />, [])
  const terminalElement = useMemo(() => <TerminalPanel />, [])
  const workspaceElement = useMemo(
    () => <WorkspaceContent>{children}</WorkspaceContent>,
    [children]
  )

  const safeShellWidth = shellPanelsWidth > 0 ? shellPanelsWidth : 1440
  const sidebarSizeRange = resolvePanelSizeRange(
    sidebarMinWidth,
    sidebarMaxWidth,
    safeShellWidth
  )
  const auxSizeRange = resolvePanelSizeRange(
    auxMinWidth,
    auxMaxWidth,
    safeShellWidth
  )

  const safeMainHeight = mainPanelsHeight > 0 ? mainPanelsHeight : 900
  const terminalSizeRange = resolvePanelSizeRange(
    terminalMinHeight,
    terminalMaxHeight,
    safeMainHeight
  )
  // A panel's starting size inside the bounds it has now (none while it is
  // closed): one outside them is what the panels library clamps anyway, and
  // warns about in the console on every launch.
  const startSize = (
    open: boolean,
    size: number,
    range: { minSize: number; maxSize: number }
  ) => (open ? clamp(size, range.minSize, range.maxSize) : 0)
  // The middle takes the rest, so the starting sizes still add up to the
  // whole (the library warns about a layout that does not, too).
  const sidebarStart = startSize(sidebarOpen, 18, sidebarSizeRange)
  const auxStart = startSize(auxOpen, 18, auxSizeRange)
  const terminalStart = startSize(terminalOpen, 28, terminalSizeRange)

  return (
    <div
      ref={shellContainerRef}
      className="flex flex-1 min-h-0 overflow-hidden"
    >
      <ResizablePanelGroup
        id={FOLDER_SHELL_GROUP_ID}
        ref={shellGroupRef}
        direction="horizontal"
        onLayout={handleShellLayout}
        className={shellSlideAnimating ? "panel-slide-animating" : undefined}
      >
        <ResizablePanel
          id={FOLDER_SHELL_LEFT_PANEL_ID}
          order={1}
          defaultSize={sidebarStart}
          style={sidebarPanelStyle}
          minSize={sidebarOpen ? sidebarSizeRange.minSize : 0}
          maxSize={sidebarOpen ? sidebarSizeRange.maxSize : 0}
        >
          {/* `bg-sidebar` on the wrapper (not just the Sidebar surface) so the
              collapse never flashes white: Sidebar `return null`s the instant
              it closes, but the panel keeps a shrinking width for the 240ms
              slide — an un-backed wrapper would show the root `bg-background`
              (white) through that gap. */}
          <div className="h-full min-h-0 overflow-hidden ws-surface-sidebar">
            {sidebarElement}
          </div>
        </ResizablePanel>

        <ResizableHandle
          withHandle
          disabled={!sidebarOpen}
          className={
            sidebarOpen ? "" : "pointer-events-none w-0 opacity-0 after:w-0"
          }
        />

        <ResizablePanel
          id={FOLDER_SHELL_MAIN_PANEL_ID}
          order={2}
          defaultSize={Math.max(10, 100 - sidebarStart - auxStart)}
          minSize={10}
        >
          <main
            ref={mainContainerRef}
            className="flex h-full min-h-0 flex-col overflow-hidden"
          >
            <ResizablePanelGroup
              id={FOLDER_MAIN_GROUP_ID}
              ref={mainGroupRef}
              direction="vertical"
              onLayout={handleMainLayout}
              className={
                terminalAnimating ? "panel-slide-animating" : undefined
              }
            >
              <ResizablePanel
                id={FOLDER_MAIN_WORKSPACE_PANEL_ID}
                order={1}
                defaultSize={Math.max(15, 100 - terminalStart)}
                minSize={15}
              >
                <ExtensionAuxOverhangProvider value={extensionAuxOverhang}>
                  {workspaceElement}
                </ExtensionAuxOverhangProvider>
              </ResizablePanel>

              {/* Closed, the handle gives up its BOX, not just its paint — and
                  the override has to carry the same
                  `data-[panel-group-direction=vertical]` prefix the base size
                  does. A bare `h-0` is (0,1,0) against that rule's (0,2,0)
                  attribute selector and tailwind-merge keeps both (different
                  modifier sets), so it loses in silence: the closed terminal
                  kept a 1px invisible strip of the app background between the
                  workspace and the status bar, which reads as a gap under a
                  browser page or an HTML preview (the only panes that paint to
                  their own edge). The horizontal handles' `w-0` needs no
                  prefix — their base `w-px` is unprefixed, so twMerge drops
                  it. */}
              <ResizableHandle
                withHandle
                disabled={!terminalOpen}
                className={
                  terminalOpen
                    ? ""
                    : "pointer-events-none opacity-0 data-[panel-group-direction=vertical]:h-0 data-[panel-group-direction=vertical]:after:h-0"
                }
              />

              <ResizablePanel
                id={FOLDER_MAIN_TERMINAL_PANEL_ID}
                order={2}
                defaultSize={terminalStart}
                style={terminalPanelStyle}
                minSize={terminalOpen ? terminalSizeRange.minSize : 0}
                maxSize={terminalOpen ? terminalSizeRange.maxSize : 0}
              >
                <div className="h-full min-h-0 overflow-hidden">
                  {terminalElement}
                </div>
              </ResizablePanel>
            </ResizablePanelGroup>
          </main>
        </ResizablePanel>

        <ResizableHandle
          withHandle
          disabled={!auxOpen}
          className={
            auxOpen ? "" : "pointer-events-none w-0 opacity-0 after:w-0"
          }
        />

        <ResizablePanel
          id={FOLDER_SHELL_RIGHT_PANEL_ID}
          order={3}
          defaultSize={auxStart}
          style={auxPanelStyle}
          minSize={auxOpen ? auxSizeRange.minSize : 0}
          maxSize={auxOpen ? auxSizeRange.maxSize : 0}
        >
          {/* Transparent canvas so the right column reads like the middle
              conversation area (its own frosted chrome — the aux toolbar — sits
              on top): with a background image on, the file tree shows the image
              through instead of a second frosted layer over the toolbar. The
              paired `bg-background` is the off-state (image disabled): equivalent
              to the old opaque wrapper, so the 240ms collapse slide still never
              flashes white while AuxPanel `return null`s. */}
          <div className="h-full min-h-0 overflow-hidden bg-background ws-transparent-bg">
            {auxElement}
          </div>
        </ResizablePanel>
      </ResizablePanelGroup>
    </div>
  )
}

function FolderLayoutShell({ children }: { children: React.ReactNode }) {
  const isMobile = useIsMobile()
  const { isWindows, isLinux } = usePlatform()
  const winLinuxControls = isDesktop() && (isWindows || isLinux)
  const {
    workspaceBgEnabled,
    workspaceBgImageUrl,
    workspaceBgMaskOpacity,
    workspaceBgImageBlur,
    workspaceBgFillMode,
  } = useWorkspaceBackground()
  const showBackground = workspaceBgEnabled && workspaceBgImageUrl !== null
  const fillStyle = FILL_MODE_STYLE[workspaceBgFillMode]

  return (
    <div className="fixed inset-0 flex flex-col overflow-hidden bg-background text-foreground pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)]">
      {/* 用户背景图片：铺在整个工作区底层。根 div 是 fixed，已建立层叠上下文，故
          -z-10 绘于自身 bg-background 之上、所有流内容之下。遮罩是朝 --background 的
          面纱（明暗自适配），保证内容可读；结构性面板的半透明由 globals.css 的
          [data-workspace-bg] 规则处理，不在此。 */}
      {showBackground && (
        <>
          <div
            aria-hidden
            className="pointer-events-none absolute inset-0 -z-10 bg-center"
            style={{
              backgroundImage: `url("${workspaceBgImageUrl}")`,
              backgroundSize: fillStyle.size,
              backgroundRepeat: fillStyle.repeat,
              filter: workspaceBgImageBlur
                ? `blur(${workspaceBgImageBlur}px)`
                : undefined,
            }}
          />
          <div
            aria-hidden
            className="pointer-events-none absolute inset-0 -z-10"
            style={{
              backgroundColor: `color-mix(in oklch, var(--background) ${Math.round(
                workspaceBgMaskOpacity * 100
              )}%, transparent)`,
            }}
          />
        </>
      )}
      {/* Global shortcuts + the search / remote-directory dialogs (formerly
          owned by the full-width FolderTitleBar). Mounted on both platforms. */}
      <WorkspaceChromeController />
      {isMobile ? (
        <>
          {/* Mobile keeps the visible full-width bar; desktop moved its buttons
              into fixed corner overlays (LeftEdgeChrome / RightEdgeChrome). */}
          <FolderTitleBar />
          <MobileFolderWorkspaceShell>{children}</MobileFolderWorkspaceShell>
        </>
      ) : (
        <FolderWorkspaceShell>{children}</FolderWorkspaceShell>
      )}
      <StatusBar />
      {/* Desktop window chrome, pinned to the window corners so it never moves —
          or re-mounts — when the side panels open/close (that re-parenting is
          what made the old in-header clusters flicker). Left = sidebar toggle +
          search; right = terminal/aux/settings, sitting to the LEFT of the
          Windows/Linux caption buttons; then the caption buttons themselves
          (self-null on macOS/web). Each edge column reserves the matching width
          beneath these (see leftChromeReserve / rightChromeReserve). */}
      {!isMobile && (
        <>
          <div className="absolute left-0 top-0 z-50 h-10">
            <LeftEdgeChrome />
          </div>
          <div
            className="absolute top-0 z-50 h-10"
            style={{ right: winLinuxControls ? WINDOW_CAPTION_WIDTH : 0 }}
          >
            <RightEdgeChrome />
          </div>
          <div className="absolute right-0 top-0 z-50 h-10">
            <WindowControls />
          </div>
        </>
      )}
      <AppToaster
        position="bottom-right"
        duration={TOAST_DURATION_MS}
        closeButton
      />
    </div>
  )
}

function WorkspaceLayoutInner({ children }: { children: React.ReactNode }) {
  return (
    <AppWorkspaceProvider>
      <AlertProvider>
        <GitCredentialProvider>
          <TaskProvider>
            <AcpConnectionsProvider>
              <DelegationProvider>
                <ConversationStatusEventBridge />
                {/* Tag definitions (names, colours) for every chip in this
                    window; which tags a conversation carries rides on its
                    summary instead. */}
                <ConversationTagsSync />
                <AssistantsSync />
                {/* Extension contributions (plan §8.1); does nothing while
                    "Experimental: Extensions" is off. */}
                <ExtensionsSync />
                {/* The tag manager, opened from tag pickers, folder menus and
                    the sidebar's tag filter — all popovers or menus that
                    unmount as they close, so none can host it. */}
                <ConversationTagsManagerHost />
                <ConversationRuntimeProvider>
                  <WorkspaceProvider>
                    <TabProvider>
                      <TabKeysSync />
                      <BrowserEventsBridge />
                      {/* Beside the events bridge and not inside it: that one
                          stops where no built-in browser exists, and a local
                          server is worth hearing about in web mode too (the
                          port bridge can show it). */}
                      <BrowserServiceBridge />
                      {/* Mounted beside the bridge, not inside a tab: the tab
                          an agent asks to run code on is usually not the one
                          the person is looking at. */}
                      <BrowserEvalConfirm />
                      {/* Here and not in the browser tab it is opened from:
                          only the tab on screen is mounted, and a tab opening
                          on its own would take the marks with it. */}
                      <BrowserScreenshotMarkupHost />
                      <BrowserTabsPersistence />
                      <BrowserTabsSuspender />
                      <HeavyPluginsWarmup />
                      <WorkspaceRestoreNotices />
                      {/* Always mounted: external-change conflicts must be
                            resolvable even with the aux file tree closed. */}
                      <ExternalConflictDialog />
                      <SidebarProvider>
                        <AuxPanelProvider>
                          <TerminalProvider>
                            <SearchDialogProvider>
                              <AutomationsViewProvider>
                                <TasksViewProvider>
                                  {/* Hands back unsent guidance of a task
                                        deleted meanwhile, whichever page is
                                        open. */}
                                  <GuideDraftRescue />
                                  {/* Always mounted, like the two view
                                        providers around it: the Harness page
                                        unmounts whenever its route is left,
                                        so the section it was on, what it was
                                        asked to open and its sections' state
                                        are kept here. The host is the provider
                                        plus the backend's answer on whether
                                        the catalog is offered (the
                                        CODEG_HARNESS switch). */}
                                  <HarnessViewHost>
                                    {/* The host's update check of what it
                                          installed from Harness: the
                                          sidebar's badge count, kept current
                                          with the page closed. */}
                                    <HarnessUpdatesSync />
                                    <PersonalAgentProvider>
                                      <PersonalAgentViewScope>
                                        <WorkbenchRouteProvider>
                                          <WorkbenchRouteConversationSync />
                                          {/* Inside WorkbenchRouteProvider: they
                                              show the conversations for the one
                                              they open, which may be the tab
                                              already active under the view the
                                              window opened on. */}
                                          <DeepLinkBootstrap />
                                          <PetFocusBridge />
                                          {/* The task editor a message's "create
                                              task" opens over the page it is on:
                                              a transcript shows in a tab, a canvas
                                              card or a drawer on any route, and
                                              none of them keeps one of its own. */}
                                          <TaskFromMessageHost />
                                          {/* Inside WorkbenchRouteProvider: the
                                              listener calls openConversations() to
                                              surface a launcher-opened folder. */}
                                          <WorkspaceOpenFolderListener />
                                          {/* Another window's "open the
                                              assistants page's settings". */}
                                          <PersonalAgentOpenBridge />
                                          {/* Inside the assistants' provider:
                                              the web's title counts them. */}
                                          <WorkspaceDocumentTitle />
                                          {/* An "Open in Codeg" link for a Harness
                                              item opens it here, inside the route
                                              and the Harness view it needs: the
                                              page's own ?harness=, or the address
                                              PetFocusBridge claimed. */}
                                          <HarnessLinkBootstrap />
                                          {/* Inside WorkbenchRouteProvider and
                                              the aux panel's provider: an
                                              extension's "open panel" and a
                                              notification's "open" act through
                                              both. Both do nothing while
                                              "Experimental: Extensions" is off. */}
                                          <ExtensionUiEvents />
                                          <CommandPaletteHost />
                                          <FolderLayoutShell>
                                            {children}
                                          </FolderLayoutShell>
                                        </WorkbenchRouteProvider>
                                      </PersonalAgentViewScope>
                                    </PersonalAgentProvider>
                                  </HarnessViewHost>
                                </TasksViewProvider>
                              </AutomationsViewProvider>
                            </SearchDialogProvider>
                          </TerminalProvider>
                        </AuxPanelProvider>
                      </SidebarProvider>
                    </TabProvider>
                  </WorkspaceProvider>
                </ConversationRuntimeProvider>
              </DelegationProvider>
            </AcpConnectionsProvider>
          </TaskProvider>
        </GitCredentialProvider>
      </AlertProvider>
    </AppWorkspaceProvider>
  )
}

export default function WorkspaceLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <Suspense>
      <RemoteConnectionGate>
        <UpdateProvider>
          <WorkspaceLayoutInner>{children}</WorkspaceLayoutInner>
        </UpdateProvider>
      </RemoteConnectionGate>
    </Suspense>
  )
}
