"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react"
import {
  CircleDot,
  Folder,
  FolderPen,
  GitCommit,
  GitPullRequestArrow,
  ListChecks,
  ListTodo,
  NotebookPen,
  Puzzle,
  ReceiptText,
  Zap,
  type LucideIcon,
} from "lucide-react"
import { useTranslations } from "next-intl"
import {
  useAuxPanelContext,
  type AuxPanelTab,
  type AuxTabKey,
} from "@/contexts/aux-panel-context"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useTabStore } from "@/contexts/tab-context"
import { useActiveProjectFolderId } from "@/hooks/use-active-project-folder"
import { useAuxTabActive } from "@/hooks/use-aux-tab-active"
import { useIsActiveChatMode } from "@/hooks/use-is-active-chat-mode"
import { useIsMobile } from "@/hooks/use-mobile"
import { usePlatform } from "@/hooks/use-platform"
import { useTabReselect } from "@/hooks/use-tab-reselect"
import { useZoomLevel } from "@/hooks/use-appearance"
import {
  AUX_PANEL_TABS,
  isAuxPanelTab,
  isExtensionAuxTab,
  useAuxTabOrder,
  visibleAuxTabOrder,
  type AuxTabOrder,
} from "@/lib/aux-panel-tab-order"
import { useFolderForgeProvider } from "@/lib/forge-provider-cache"
import { isDesktop } from "@/lib/platform"
import { rightChromeReserve } from "@/lib/window-chrome"
import { useExtensionWorkspaceActionsWidth } from "@/components/extensions/mounts/workspace-actions"
import { cn } from "@/lib/utils"
import { Tabs, TabsList, TabsTrigger, TabsContent } from "@/components/ui/tabs"
import {
  useExtensionAuxTabs,
  type ExtensionAuxTab,
} from "@/components/extensions/aux-tabs"
import { ExtensionIcon } from "@/components/extensions/extension-icon"
import { ExtensionPanelHost } from "@/components/extensions/panel-host"
import {
  ExtensionPanelShownProvider,
  useExtensionWindowPlace,
} from "@/components/extensions/panel-context"
import { AuxPanelTabRail } from "./aux-panel-tab-rail"
import { ChromeReserve } from "./chrome-reserve"
import { Island } from "./island"
import { IslandTab, IslandTabStrip } from "./island-tab"
import { SessionDetailsTab } from "./aux-panel-session-details-tab"
import { FileTreeTab } from "./aux-panel-file-tree-tab"
import { GitChangesTab } from "./aux-panel-git-changes-tab"
import { GitLogTab } from "./aux-panel-git-log-tab"
import { AutomationsAuxTab } from "./aux-panel-automations-tab"
import { TasksAuxTab } from "./aux-panel-tasks-tab"
import { ForgeAuxTab } from "./aux-panel-forge-tab"
import { ProjectKnowledgeTab } from "./aux-panel-project-knowledge-tab"
import { ProjectTodoTab } from "./aux-panel-project-todo-tab"

const LAZY_TABS: AuxPanelTab[] = [
  "file_tree",
  "changes",
  "git_log",
  "automations",
  "tasks",
  "issues",
  "pull_requests",
  "project_knowledge",
  "project_todo",
]

/** Mounted on first view and kept: the built-in work tabs, and every
 *  extension tab (its panel may hold a live iframe). */
function isLazyTab(tab: AuxTabKey): boolean {
  return isExtensionAuxTab(tab) || LAZY_TABS.includes(tab)
}

// Icon for every aux tab. The desktop rail and the mobile tab row both map the
// stored order (see `aux-panel-tab-order.ts`) over these, so the two surfaces
// can never drift.
// The work tabs wear the left sidebar's own glyphs for the same pages
// (automations, to-dos) and the repository panel's state glyphs for an open
// issue and an open pull request.
const TAB_ICONS: Record<AuxPanelTab, LucideIcon> = {
  session_details: ReceiptText,
  file_tree: Folder,
  changes: FolderPen,
  git_log: GitCommit,
  automations: Zap,
  tasks: ListTodo,
  project_todo: ListChecks,
  issues: CircleDot,
  pull_requests: GitPullRequestArrow,
  project_knowledge: NotebookPen,
}
// The three folder-content tabs share one label namespace (Folder.auxPanel.tabs);
// session details resolves from its own (Folder.sessionDetails.menuLabel), and
// the work tabs are named exactly as the pages they mirror. The value type is
// the literal key union so next-intl's typed `t()` accepts it.
const FOLDER_TAB_LABEL_KEY: Record<
  "file_tree" | "changes" | "git_log",
  "files" | "changes" | "commits"
> = {
  file_tree: "files",
  changes: "changes",
  git_log: "commits",
}

/** How many built-in tabs there are: a longer list holds extension tabs. */
const AUX_PANEL_TAB_COUNT = AUX_PANEL_TABS.length

/** What the tab switchers list while the folder tabs are hidden. */
const SESSION_DETAILS_ONLY: AuxTabOrder = ["session_details"]

/** The tabs a chat conversation offers: its details, and the files of its
 *  own (hidden) folder. */
const CHAT_TABS: ReadonlySet<AuxTabKey> = new Set<AuxTabKey>([
  "session_details",
  "file_tree",
])

const NO_EXTENSION_TABS: ReadonlySet<string> = new Set()

const NO_DISABLED_TABS: ReadonlyMap<AuxTabKey, string> = new Map()

/**
 * Decide which aux-panel tabs are available and which to actually show.
 *
 * The folder-scoped tabs (files/changes/commits, and the project's automations,
 * tasks, issues and pull requests) only make sense with a real folder
 * workspace open. A chat conversation offers Session Details and the Files
 * tab over its hidden chat folder (`activeFolderId`); an unsent chat draft
 * has no folder yet, so its Files tab is listed but disabled. The folderless
 * state has only Session Details. The extensions' tabs follow the folder tabs (plan deltas D53).
 * `effectiveTab` keeps the rendered selection valid even when the stored
 * `activeTab` is a now-hidden tab, or an extension tab whose extension is
 * gone (`extensionTabs` lists the ones contributed now), avoiding a
 * one-frame flash before the reconciling effect corrects the stored value.
 */
export function resolveAuxTabView(
  activeTab: AuxTabKey,
  activeFolderId: number | null,
  isChatMode: boolean,
  extensionTabs: ReadonlySet<string> = NO_EXTENSION_TABS
): {
  showFolderTabs: boolean
  showChatTabs: boolean
  filesDisabled: boolean
  effectiveTab: AuxTabKey
} {
  const showFolderTabs = activeFolderId != null && !isChatMode
  const showChatTabs = isChatMode
  const filesDisabled = isChatMode && activeFolderId == null
  const available = showFolderTabs
    ? isAuxPanelTab(activeTab) || extensionTabs.has(activeTab)
    : showChatTabs &&
      CHAT_TABS.has(activeTab) &&
      !(filesDisabled && activeTab === "file_tree")
  return {
    showFolderTabs,
    showChatTabs,
    filesDisabled,
    effectiveTab: available ? activeTab : "session_details",
  }
}

/** A tab of a host's own after the panel's, in the phone layout only — the
 *  phone UI's terminal. The host keeps whether it is the one shown. */
export interface AuxPanelExtraTab {
  /** Never one of the panel's own keys. */
  key: string
  label: string
  icon: ReactNode
  /** Rendered while it is the tab shown. */
  content: ReactNode
  selected: boolean
  onSelectedChange: (selected: boolean) => void
}

interface AuxPanelProps {
  /** The phone layout whatever the window's width (the phone UI's drawer,
   *  which a phone turned sideways would otherwise get the rail in). */
  phoneLayout?: boolean
  extraTab?: AuxPanelExtraTab
  /** Phone layout only: what goes above the row of tabs, given the shown
   *  tab's title (a drawer's header). */
  renderHeader?: (title: string) => ReactNode
  /** A tab the user picked (one of the panel's own, or the extra tab's key):
   *  never the panel's own falling back from a tab it cannot show. */
  onTabPicked?: (key: string) => void
}

export function AuxPanel({
  phoneLayout = false,
  extraTab,
  renderHeader,
  onTabPicked,
}: AuxPanelProps = {}) {
  const t = useTranslations("Folder.auxPanel.tabs")
  const tDetails = useTranslations("Folder.sessionDetails")
  const tAux = useTranslations("Folder.auxPanel")
  const tAutomations = useTranslations("Automations")
  const tTasks = useTranslations("Tasks")
  const tForge = useTranslations("Forge")
  const tKnowledge = useTranslations("ProjectKnowledge")
  const tTodo = useTranslations("ProjectTodo")
  const { isOpen, activeTab, setActiveTab, setOpen } = useAuxPanelContext()
  const { activeFolderId, activeFolder } = useActiveFolder()
  const isChatMode = useIsActiveChatMode()
  // In chat mode only the conversation's own hidden chat folder counts: an
  // unsent chat draft has none yet (its tab's folder id is 0, a folder that
  // doesn't exist), so its Files tab stays disabled.
  const viewFolderId = isChatMode
    ? activeFolder?.kind === "chat"
      ? activeFolder.id
      : null
    : activeFolderId
  const narrow = useIsMobile()
  const isMobile = phoneLayout || narrow
  const { isWindows, isLinux } = usePlatform()
  const { zoomLevel } = useZoomLevel()
  // Extension workspace buttons widen the right chrome (extensions plan §8.5).
  const extensionActionsWidth = useExtensionWorkspaceActionsWidth()
  const tabOrder = useAuxTabOrder()
  const extensionTabs = useExtensionAuxTabs()
  const extensionTabByKey = useMemo(
    () => new Map(extensionTabs.map((tab) => [tab.key, tab] as const)),
    [extensionTabs]
  )
  const extensionTabKeys = useMemo(
    () => extensionTabs.map((tab) => tab.key),
    [extensionTabs]
  )
  const extensionTabSet = useMemo(
    () => new Set<string>(extensionTabKeys),
    [extensionTabKeys]
  )
  const [mountedTabs, setMountedTabs] = useState<ReadonlySet<string>>(
    () => new Set<string>(isLazyTab(activeTab) ? [activeTab] : [])
  )

  const { showFolderTabs, showChatTabs, filesDisabled, effectiveTab } =
    resolveAuxTabView(activeTab, viewFolderId, isChatMode, extensionTabSet)
  // GitLab calls them merge requests, GitHub and Gitea pull requests: the tab
  // is named for the forge the project's remote is on, as the repository
  // panel's own switcher is. Looked up only while the tab is on the rail.
  const projectFolderId = useActiveProjectFolderId()
  const sessionTabId = useTabStore(
    (state) =>
      state.tabs.find(
        (tab) =>
          tab.id === state.activeTabId &&
          tab.kind === "conversation" &&
          tab.folderId === activeFolderId
      )?.id
  )
  const forgeProvider = useFolderForgeProvider(
    isOpen && showFolderTabs ? projectFolderId : null
  )

  // Ensure the shown tab is mounted (covers both user clicks and programmatic changes)
  if (isOpen && isLazyTab(effectiveTab) && !mountedTabs.has(effectiveTab)) {
    setMountedTabs((prev) => new Set(prev).add(effectiveTab))
  }

  // Reconcile the stored selection when its tab disappears (e.g. a folder-only
  // tab on entering a chat session) or the extension tab it names is no longer contributed, so
  // other consumers of `activeTab` stay in sync with what's shown. Done in an
  // effect — never a render-time setState on the provider.
  useEffect(() => {
    if (effectiveTab !== activeTab) {
      setActiveTab("session_details")
    }
  }, [effectiveTab, activeTab, setActiveTab])

  // The host's extra tab, shown in place of the panel's own (phone only).
  const shownExtra = isMobile && extraTab?.selected ? extraTab : null
  const extraShown = shownExtra != null
  const shownValue: string = shownExtra ? shownExtra.key : effectiveTab
  const handleTabValueChange = useCallback(
    (value: string) => {
      if (extraTab && value === extraTab.key) {
        extraTab.onSelectedChange(true)
        onTabPicked?.(value)
        return
      }
      extraTab?.onSelectedChange(false)
      if (isAuxPanelTab(value) || isExtensionAuxTab(value)) {
        setActiveTab(value)
        onTabPicked?.(value)
      }
    },
    [setActiveTab, extraTab, onTabPicked]
  )

  // Clicking the tab that is already showing hides the panel, on the desktop
  // rail and in the mobile drawer alike.
  const closePanel = useCallback(() => setOpen(false), [setOpen])

  // The window-chrome overlay (terminal / aux / settings, plus the native
  // caption buttons on desktop Windows/Linux) floats over the top strip's
  // RIGHT end. The strip keeps exactly that much blank, so the title truncates
  // before it can run underneath.
  const winLinuxControls = isDesktop() && (isWindows || isLinux)
  const rightReserve = rightChromeReserve(
    winLinuxControls,
    zoomLevel,
    extensionActionsWidth
  )

  const tabLabel = useCallback(
    (tab: AuxTabKey) => {
      if (!isAuxPanelTab(tab)) return extensionTabByKey.get(tab)?.label ?? ""
      switch (tab) {
        case "session_details":
          return tDetails("menuLabel")
        case "automations":
          return tAutomations("title")
        case "tasks":
          return tTasks("title")
        case "project_knowledge":
          return tKnowledge("title")
        case "project_todo":
          return tTodo("title")
        case "issues":
          return tForge("tabIssues")
        case "pull_requests":
          return tForge(
            forgeProvider === "gitlab" || forgeProvider === "cnb"
              ? "tabMrs"
              : "tabPrs"
          )
        default:
          return t(FOLDER_TAB_LABEL_KEY[tab])
      }
    },
    [
      t,
      tDetails,
      tAutomations,
      tTasks,
      tForge,
      tKnowledge,
      tTodo,
      forgeProvider,
      extensionTabByKey,
    ]
  )

  // The built-in tabs' glyphs, or the image / lucide name an extension's
  // panel declares.
  const tabIcon = useCallback(
    (tab: AuxTabKey, className: string): ReactNode => {
      if (isAuxPanelTab(tab)) {
        const Icon = TAB_ICONS[tab]
        return <Icon className={className} />
      }
      const extensionTab = extensionTabByKey.get(tab)
      if (!extensionTab) return <Puzzle className={className} />
      return (
        <ExtensionIcon
          icon={extensionTab.icon}
          extension={extensionTab.extension}
          fallback={Puzzle}
          className={className}
        />
      )
    },
    [extensionTabByKey]
  )

  // Extension tabs show only while their extension contributes them; one
  // that is away keeps its slot in the stored order (see
  // `aux-panel-tab-order.ts`).
  // A chat conversation's two tabs keep the stored order between them.
  const shownTabs = useMemo(
    () =>
      showFolderTabs
        ? visibleAuxTabOrder(tabOrder, extensionTabKeys)
        : showChatTabs
          ? tabOrder.filter((tab) => CHAT_TABS.has(tab))
          : SESSION_DETAILS_ONLY,
    [showFolderTabs, showChatTabs, tabOrder, extensionTabKeys]
  )

  // Tabs listed but not usable yet, each with the reason its hover shows.
  const disabledTabs = useMemo<ReadonlyMap<AuxTabKey, string>>(
    () =>
      filesDisabled
        ? new Map([["file_tree", tAux("chatFilesUnavailable")]])
        : NO_DISABLED_TABS,
    [filesDisabled, tAux]
  )

  // The mobile tab row scrolls once extensions (or a host's own tab) add
  // tabs to it.
  const rowScrolls =
    shownTabs.length + (extraTab && isMobile ? 1 : 0) > AUX_PANEL_TAB_COUNT

  if (!isOpen) return null

  const panels = (
    <>
      <TabsContent
        value="session_details"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        <SessionDetailsTab />
      </TabsContent>
      <TabsContent
        value="file_tree"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("file_tree") ? <FileTreeTab /> : null}
      </TabsContent>
      <TabsContent
        value="changes"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("changes") ? <GitChangesTab /> : null}
      </TabsContent>
      <TabsContent
        value="git_log"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("git_log") ? <GitLogTab /> : null}
      </TabsContent>
      <TabsContent
        value="automations"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("automations") ? <AutomationsAuxTab /> : null}
      </TabsContent>
      <TabsContent
        value="tasks"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("tasks") ? <TasksAuxTab /> : null}
      </TabsContent>
      <TabsContent
        value="issues"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("issues") ? (
          <ForgeAuxTab auxTab="issues" forgeTab="issues" />
        ) : null}
      </TabsContent>
      <TabsContent
        value="project_knowledge"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("project_knowledge") && projectFolderId != null ? (
          <ProjectKnowledgeTab
            projectKey={String(projectFolderId)}
            sessionTabId={sessionTabId}
          />
        ) : null}
      </TabsContent>
      <TabsContent
        value="project_todo"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("project_todo") && projectFolderId != null ? (
          <ProjectTodoTab projectKey={String(projectFolderId)} />
        ) : null}
      </TabsContent>
      <TabsContent
        value="pull_requests"
        forceMount
        className="mt-0 flex-1 min-h-0 overflow-hidden"
      >
        {mountedTabs.has("pull_requests") ? (
          <ForgeAuxTab auxTab="pull_requests" forgeTab="prs" />
        ) : null}
      </TabsContent>
      {extensionTabs.map((tab) => (
        <ExtensionAuxTabContent
          key={tab.key}
          tab={tab}
          mounted={mountedTabs.has(tab.key)}
          selected={tab.key === effectiveTab}
        />
      ))}
      {extraTab && isMobile ? (
        <TabsContent
          value={extraTab.key}
          className="mt-0 flex-1 min-h-0 overflow-hidden"
        >
          {shownExtra ? shownExtra.content : null}
        </TabsContent>
      ) : null}
    </>
  )

  return (
    // Desktop: no background of its own — the top strip sits on the
    // workspace canvas, and the tabs and the rail in one island (`Island`).
    // Mobile (Drawer) is unchanged — keep the sidebar shade.
    <aside
      className={cn(
        "group/aux-panel flex h-full min-h-0 flex-col overflow-hidden text-sidebar-foreground select-none",
        // 抽屉里的 ws-surface（会话详情吸顶的分组标题等）画抽屉自己的颜色，
        // 否则会在 bg-sidebar 上叠出一条 bg-background 的色带。globals.css 里
        // 的 .ws-surface 不在 layer 里，压得过工具类，所以要 `!`。
        isMobile ? "bg-sidebar [&_.ws-surface]:bg-sidebar!" : ""
      )}
    >
      <Tabs
        value={shownValue}
        onValueChange={handleTabValueChange}
        // The desktop switcher is a vertical rail, so ↑/↓ walk it; the mobile
        // row stays horizontal.
        orientation={isMobile ? "horizontal" : "vertical"}
        className="flex h-full min-h-0 flex-col gap-0"
      >
        {isMobile ? (
          <>
            {renderHeader?.(
              shownExtra ? shownExtra.label : tabLabel(effectiveTab)
            )}
            {/* Mobile (Drawer): full-width underline tabs + a divider, in the
                stored order. Not draggable — a sideways drag in the row would
                fight the drawer's own swipe-to-close. */}
            <TabsList
              // The phone UI's drawer: a segmented control, its two ends on
              // the content's (the details' 1rem gutter), the tabs sharing
              // its width evenly. Elsewhere, underline tabs over a divider.
              variant={phoneLayout ? "default" : "line"}
              // A scrolling row keeps its swipes: in a right-to-left layout
              // it starts at the very edge Base UI dismisses the drawer from,
              // which would take the swipe that reveals the hidden tabs.
              // Swipes that start elsewhere still close the drawer.
              data-base-ui-swipe-ignore={rowScrolls ? "" : undefined}
              className={cn(
                "shrink-0 justify-start",
                phoneLayout
                  ? "mx-4 mb-2 h-9 w-auto self-stretch group-data-horizontal/tabs:h-9"
                  : "h-10 w-full border-b border-border px-3 ws-chrome-border group-data-horizontal/tabs:h-10",
                // Extension tabs can outgrow the drawer's width: then the row
                // scrolls sideways, so every tab stays reachable. Without
                // them, unchanged.
                rowScrolls &&
                  "overflow-x-auto overflow-y-hidden overscroll-x-contain [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
              )}
            >
              {shownTabs.map((tab) => (
                <MobileAuxTabTrigger
                  key={tab}
                  tab={tab}
                  label={tabLabel(tab)}
                  icon={tabIcon(tab, phoneLayout ? "size-4" : "h-3.5 w-3.5")}
                  selected={tab === shownValue}
                  disabledReason={disabledTabs.get(tab)}
                  onReselect={closePanel}
                  inScrollingRow={rowScrolls}
                  segment={phoneLayout}
                />
              ))}
              {extraTab ? (
                <MobileAuxTabTrigger
                  tab={extraTab.key}
                  label={extraTab.label}
                  icon={extraTab.icon}
                  selected={extraShown}
                  onReselect={closePanel}
                  inScrollingRow={rowScrolls}
                  segment={phoneLayout}
                />
              ) : null}
              {/* Trailing drag region lets the empty part of the tab row move
                  the window. None in the phone UI's drawer: there is no
                  window to move, and it would take a share of the row. */}
              {phoneLayout ? null : (
                <div data-tauri-drag-region className="h-full min-w-0 flex-1" />
              )}
            </TabsList>
            {panels}
          </>
        ) : (
          <>
            {/* Desktop top strip, on the canvas: the open tab's name as a tab
                seated on the island below, like the conversation tabs beside
                it. It shares this h-10 row with the fixed top-right
                window-chrome overlay, which floats over the reserved slot at
                its end; the rest is a window-drag region, the row being the
                window's top edge. */}
            <div className="island-strip flex h-10 shrink-0 items-stretch">
              <IslandTabStrip className="shrink">
                <IslandTab>
                  {tabIcon(effectiveTab, "size-3.5 shrink-0")}
                  <span className="min-w-0 truncate">
                    {tabLabel(effectiveTab)}
                  </span>
                </IslandTab>
              </IslandTabStrip>
              <div data-tauri-drag-region className="h-full min-w-0 flex-1" />
              <ChromeReserve width={rightReserve} />
            </div>
            {/* One island: the tabs, each opening on its own toolbar, and the
                rail down its end edge — they show and hide together. */}
            <Island className="flex-1 flex-row">
              <div className="flex min-w-0 flex-1 flex-col">{panels}</div>
              <AuxPanelTabRail
                tabs={shownTabs}
                visible={showFolderTabs || showChatTabs}
                iconOf={tabIcon}
                labelOf={tabLabel}
                activeTab={effectiveTab}
                disabledTabs={disabledTabs}
                onReselect={closePanel}
              />
            </Island>
          </>
        )}
      </Tabs>
    </aside>
  )
}

/** One tab of the mobile drawer's row. A tap on the tab already showing
 *  closes the drawer, as a click does on the desktop rail. */
function MobileAuxTabTrigger({
  tab,
  label,
  icon,
  selected,
  disabledReason,
  onReselect,
  inScrollingRow,
  segment = false,
}: {
  /** One of the panel's tabs, or a host's extra one. */
  tab: string
  label: string
  icon: ReactNode
  selected: boolean
  /** Set while the tab is listed but can't be opened yet: why. */
  disabledReason?: string
  onReselect: () => void
  /** The row scrolls (extension tabs): keep the tab's width, and lift the
   *  selected underline inside the row, which now clips what hangs below. */
  inScrollingRow: boolean
  /** A segment of the phone drawer's control: round, inside its round
   *  ends. */
  segment?: boolean
}) {
  const { triggerProps } = useTabReselect(selected, onReselect)
  return (
    <TabsTrigger
      value={tab}
      title={disabledReason ?? label}
      aria-label={label}
      disabled={disabledReason != null}
      className={cn(
        segment && "rounded-4xl",
        inScrollingRow &&
          (segment
            ? "shrink-0"
            : "shrink-0 group-data-horizontal/tabs:after:bottom-[-3px]")
      )}
      {...triggerProps}
    >
      {icon}
    </TabsTrigger>
  )
}

/** An extension's tab body: its panel, mounted on first view like the
 *  built-in work tabs, and kept while the extension contributes it. The
 *  window context is read here, so the panel itself follows the active
 *  conversation only while an extension tab exists. On screen while it is
 *  the tab shown of a panel in view, never in chat mode. */
function ExtensionAuxTabContent({
  tab,
  mounted,
  selected,
}: {
  tab: ExtensionAuxTab
  mounted: boolean
  selected: boolean
}) {
  // Chat mode hides the extension tabs; `selected` (from the active
  // folder) learns of it a render after the context does. Taken with the
  // context, a tab being hidden never takes the chat's.
  const { context, chatMode } = useExtensionWindowPlace()
  const shown = useAuxTabActive(tab.key) && selected && !chatMode
  return (
    <TabsContent
      value={tab.key}
      forceMount
      className="mt-0 flex-1 min-h-0 overflow-hidden"
    >
      {mounted ? (
        <ExtensionPanelShownProvider shown={shown}>
          <ExtensionPanelHost
            panelKey={tab.key}
            placement="workspace"
            context={context}
            launchTarget
            className="h-full min-h-0"
          />
        </ExtensionPanelShownProvider>
      ) : null}
    </TabsContent>
  )
}
