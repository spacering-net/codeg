"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import {
  DraftingCompass,
  Crosshair,
  Eye,
  FolderSync,
  ListChevronsDownUp,
  ListChevronsUpDown,
  LayoutTemplate,
  ListTodo,
  Map as MapIcon,
  Menu,
  MessagesSquare,
  Puzzle,
  SquarePen,
  Zap,
  type LucideIcon,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useSidebarContext } from "@/contexts/sidebar-context"
import { useTabActions } from "@/contexts/tab-context"
import { useAutomationsView } from "@/contexts/automations-view-context"
import { useHarnessView } from "@/contexts/harness-view-context"
import { useTasksView } from "@/contexts/tasks-view-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useFolderTabsStore } from "@/stores/folder-tabs-store"
import {
  SidebarConversationList,
  type SidebarConversationListHandle,
} from "@/components/conversations/sidebar-conversation-list"
import { HarnessUpdatesBadge } from "@/components/harness/harness-updates-badge"
import { LabelWithHint } from "@/components/layout/label-with-hint"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useIsMobile } from "@/hooks/use-mobile"
import { useIsMac } from "@/hooks/use-is-mac"
import { usePlatform } from "@/hooks/use-platform"
import { useZoomLevel } from "@/hooks/use-appearance"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { formatShortcutLabel } from "@/lib/keyboard-shortcuts"
import { isDesktop } from "@/lib/platform"
import { leftChromeReserve } from "@/lib/window-chrome"
import {
  isNavItemVisible,
  loadNavItemVisibility,
  loadSidebarPluginViewMap,
  loadTagFilter,
  saveSidebarPluginView,
  saveTagFilter,
  loadShowAssistant,
  loadShowCompleted,
  loadShowRecent,
  loadShowWorktrees,
  loadSortMode,
  loadSectionOrder,
  moveSectionInOrder,
  saveNavItemVisibility,
  saveShowAssistant,
  saveShowCompleted,
  saveShowRecent,
  saveShowWorktrees,
  saveSortMode,
  saveSectionOrder,
  DEFAULT_SECTION_ORDER,
  SIDEBAR_NAV_ITEM_IDS,
  SIDEBAR_PLUGIN_VIEW_KEY,
  type SidebarNavItemId,
  type SidebarNavItemVisibility,
  type SidebarSectionId,
  type SidebarSortMode,
  type SidebarSectionOrder,
} from "@/lib/sidebar-view-mode-storage"
import { useCanvasBoardsStore } from "@/stores/canvas-boards-store"
import { useConversationTagsStore } from "@/stores/conversation-tags-store"
import {
  EMPTY_TAG_FILTER,
  pruneTagFilter,
  type TagFilter,
} from "@/lib/conversation-tags"
import {
  SidebarTagFilterBar,
  SidebarTagFilterSubmenu,
} from "@/components/conversations/sidebar-tag-filter"
import { SidebarSectionOrderControl } from "./sidebar-section-order-control"
import { HostPluginSurface } from "@/components/host-plugin-surface"
import {
  selectPluginSidebarItems,
  selectPluginSidebarViews,
  useHostPlugins,
  usePluginHostScope,
  type PluginSidebarItemPlacement,
} from "@/lib/host-plugins"
import { cn } from "@/lib/utils"

// Keyboard-shortcut hint at the trailing edge of the New chat row.
// Mirrors the folder count badge exactly — same chip (0.9375rem height,
// 0.3125rem radius, bg-primary/10, text-primary, 0.625rem text) per the request
// to match it. That pairing is also solidly legible (text-primary on
// primary/10 ≈ 14:1 light / 11:1 dark), unlike the muted-on-muted kbd it
// replaces (4.34:1). Revealed only on hover / keyboard focus of its row (each
// row is a `group`); font-mono renders the shortcut glyphs cleanly.
const SHORTCUT_BADGE_CLASS = cn(
  "ml-auto inline-flex h-[0.9375rem] shrink-0 items-center justify-center",
  "rounded-[0.3125rem] bg-primary/10 px-[0.25rem]",
  "font-mono text-[0.625rem] font-medium leading-none text-primary",
  "opacity-0 transition-opacity duration-150",
  "group-hover:opacity-100 group-focus-visible:opacity-100"
)

// Which sections the order editor should render as switched-off. Module
// constants rather than a per-render `new Set`, so the reference is stable and
// the two states are spelled out once. "Recent" is the only section with a
// visibility toggle today.
const NO_HIDDEN_SECTIONS: ReadonlySet<SidebarSectionId> = new Set()
const RECENT_HIDDEN: ReadonlySet<SidebarSectionId> = new Set(["recent"])
const DEFAULT_SIDEBAR_VIEW = "__conversations__"

// Icon per optional nav row. The visibility checkboxes in the view-options menu
// carry the same glyph as the row they switch, so that group reads as a mirror
// of the nav block rather than a column of bare labels.
const NAV_ITEM_ICONS: Record<SidebarNavItemId, LucideIcon> = {
  automations: Zap,
  tasks: ListTodo,
  forge: LayoutTemplate,
  canvas: MapIcon,
  harness: DraftingCompass,
}

/**
 * A fixed top-of-sidebar action / route row. `active` marks the row as the
 * current workbench route (selected styling); `trailing` carries a shortcut hint
 * or a count badge. Extracting this keeps every fixed nav item — and any future
 * route — on one geometry instead of copy-pasting the className. Each row is a
 * `group` so a `group-hover`-revealed trailing element works.
 */
function SidebarNavButton({
  icon: Icon,
  leading,
  label,
  tooltip,
  onClick,
  active,
  hint,
  trailing,
  placement,
}: {
  icon: LucideIcon
  /** Drawn in the icon's place (the personal agent's avatar). It takes the
   *  icon's width in the row, whatever its own, so every label starts on
   *  the same line. */
  leading?: ReactNode
  label: string
  tooltip?: string
  onClick: () => void
  active?: boolean
  /** Small text after the label: what the page holds. */
  hint?: string
  trailing?: ReactNode
  placement?: PluginSidebarItemPlacement
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={tooltip ?? label}
      aria-current={active ? "page" : undefined}
      data-sidebar-placement={placement}
      className={cn(
        "group flex h-8 w-full items-center gap-[0.4375rem] rounded-full pl-[0.4375rem] pr-1.5",
        "text-[0.875rem] text-sidebar-foreground outline-none",
        "transition-colors duration-150 hover:bg-sidebar-accent",
        "focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
        active && "bg-sidebar-primary/8"
      )}
    >
      {leading ? (
        <span className="flex w-[0.875rem] shrink-0 justify-center">
          {leading}
        </span>
      ) : (
        <Icon className="h-[0.875rem] w-[0.875rem] shrink-0 text-muted-foreground" />
      )}
      {hint ? (
        <LabelWithHint label={label} hint={hint} />
      ) : (
        <span className="truncate">{label}</span>
      )}
      {trailing}
    </button>
  )
}

// The assistants' badge lives with the assistants; the window title reads
// it from here as before.
export { useAssistantsBadge } from "@/components/personal-agent/use-assistants-badge"

export function Sidebar() {
  const t = useTranslations("Folder.sidebar")
  const locale = useLocale()
  const { isOpen, toggle } = useSidebarContext()
  const { activeFolder } = useActiveFolder()
  const { openNewConversationTab, openChatModeTab } = useTabActions()
  const { unseenFailures } = useAutomationsView()
  const { attentionCount } = useTasksView()
  const { updatesCount: harnessUpdates } = useHarnessView()
  const {
    routeId,
    setRoute,
    openConversations,
    pluginScreen,
    openPluginScreen,
  } = useWorkbenchRoute()
  const hostScope = usePluginHostScope()
  const { data: hostPlugins, transport: hostTransport } = useHostPlugins()
  const headerPluginItems = useMemo(
    () => selectPluginSidebarItems(hostPlugins, "header", locale),
    [hostPlugins, locale]
  )
  const footerPluginItems = useMemo(
    () => selectPluginSidebarItems(hostPlugins, "footer", locale),
    [hostPlugins, locale]
  )
  const pluginSidebarViews = useMemo(
    () => (hostTransport ? selectPluginSidebarViews(hostPlugins, locale) : []),
    [hostTransport, hostPlugins, locale]
  )
  const isMac = useIsMac()
  const { isMac: platformIsMac } = usePlatform()
  const { zoomLevel } = useZoomLevel()
  const { shortcuts } = useShortcutSettings()
  const isMobile = useIsMobile()
  const listRef = useRef<SidebarConversationListHandle>(null)
  // On desktop the header's top-left is owned by the fixed window-chrome overlay
  // (sidebar toggle + remote); reserve exactly its width so the view controls
  // and drag region clear it. The reserve scales with the app zoom to track the
  // rem-sized overlay buttons. Mobile has no overlay (the sidebar is a Drawer).
  const leftReserve = leftChromeReserve(platformIsMac && isDesktop(), zoomLevel)

  // `showCompleted` and `showAssistant` default OFF; `showWorktrees` and
  // `showRecent` default ON
  // (the mount effect below reconciles a persisted override). Each initial
  // value matches its own default so the pre-hydration render doesn't flash as
  // the stored preference is applied.
  const [showCompleted, setShowCompleted] = useState(false)
  const [showAssistant, setShowAssistant] = useState(false)
  const [showWorktrees, setShowWorktrees] = useState(true)
  const [showRecent, setShowRecent] = useState(true)
  // Empty = every nav row shown, which is also the hydrated default — so the
  // pre-hydration render matches for a user who never hid one.
  const [navItems, setNavItems] = useState<SidebarNavItemVisibility>({})
  const [sortMode, setSortMode] = useState<SidebarSortMode>("created")
  const [sectionOrder, setSectionOrder] = useState<SidebarSectionOrder>(
    DEFAULT_SECTION_ORDER
  )
  const [allExpanded, setAllExpanded] = useState(true)
  // Not a list preference like the rows above: it decides which conversation
  // and file tabs the window shows. Its store owns the stored value (hydrated
  // with the tab set, see `TabProvider`), so this reads it live.
  const tabsFollowFolder = useFolderTabsStore((s) => s.enabled)
  const setTabsFollowFolder = useFolderTabsStore((s) => s.setEnabled)
  // Controlled only so the tag filter's "Manage tags…" can close the menu on
  // its way to the dialog: that entry is a plain button in a panel, not a menu
  // item, so it does not close the menu by itself.
  const [viewOptionsOpen, setViewOptionsOpen] = useState(false)
  // What the user picked, persisted as picked. The list gets it PRUNED to tags
  // that still exist (below) — but only once the tag list has loaded: matching
  // needs nothing but ids, so a persisted filter applies from the first paint
  // instead of flashing the whole list and then narrowing it.
  const [rawTagFilter, setRawTagFilter] = useState<TagFilter>(EMPTY_TAG_FILTER)
  const [storedPluginViews, setStoredPluginViews] = useState<
    Record<string, string>
  >({})
  const [pluginViewsHydrated, setPluginViewsHydrated] = useState(false)
  const tagsById = useConversationTagsStore((s) => s.tagsById)
  const tagsHydrated = useConversationTagsStore((s) => s.hydrated)
  const tagFilter = useMemo(
    () =>
      tagsHydrated ? pruneTagFilter(rawTagFilter, tagsById) : rawTagFilter,
    [rawTagFilter, tagsById, tagsHydrated]
  )
  const selectedPluginViewKey =
    pluginViewsHydrated && hostScope.transportReady && hostTransport !== null
      ? (storedPluginViews[hostScope.scopeKey] ?? null)
      : null
  const activePluginSidebarView = useMemo(
    () =>
      selectedPluginViewKey
        ? (pluginSidebarViews.find(
            (view) => view.key === selectedPluginViewKey
          ) ?? null)
        : null,
    [pluginSidebarViews, selectedPluginViewKey]
  )
  const newConversationShortcutLabel = formatShortcutLabel(
    shortcuts.new_conversation,
    isMac
  )
  // General umbrella name for the eye menu (tag filter + list toggles + nav
  // rows + sort + section order). Kept generic so the accessible name / tooltip
  // stays accurate as the menu gains options.
  const viewOptionsLabel = t("viewOptions")
  const toggleExpandLabel = allExpanded
    ? t("collapseAllGroups")
    : t("expandAllGroups")
  const hiddenSections = showRecent ? NO_HIDDEN_SECTIONS : RECENT_HIDDEN

  useEffect(() => {
    // Hydrate from localStorage after mount to keep SSR/CSR markup consistent.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setShowCompleted(loadShowCompleted())
    setShowAssistant(loadShowAssistant())
    setShowWorktrees(loadShowWorktrees())
    setShowRecent(loadShowRecent())
    setNavItems(loadNavItemVisibility())
    setSortMode(loadSortMode())
    setSectionOrder(loadSectionOrder())
    setRawTagFilter(loadTagFilter())
    setStoredPluginViews(loadSidebarPluginViewMap())
    setPluginViewsHydrated(true)
  }, [])

  useEffect(() => {
    if (typeof window === "undefined") return
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key === SIDEBAR_PLUGIN_VIEW_KEY) {
        setStoredPluginViews(loadSidebarPluginViewMap())
      }
    }
    window.addEventListener("storage", onStorage)
    return () => window.removeEventListener("storage", onStorage)
  }, [])

  // Prune a stored selection ONLY once the connected host's catalog has loaded
  // (`hostPlugins !== undefined`) and confirms the view is no longer contributed
  // (disabled, removed, or contribution withdrawn). Never clear a saved choice
  // while the transport or catalog is still loading or errored.
  useEffect(() => {
    if (
      !pluginViewsHydrated ||
      !hostScope.transportReady ||
      !hostTransport ||
      hostPlugins === undefined ||
      !selectedPluginViewKey
    ) {
      return
    }
    if (pluginSidebarViews.some((view) => view.key === selectedPluginViewKey)) {
      return
    }
    const next = saveSidebarPluginView(hostScope.scopeKey, null)
    // eslint-disable-next-line react-hooks/set-state-in-effect -- prune withdrawn plugin view after host catalog settles
    setStoredPluginViews(next)
  }, [
    pluginViewsHydrated,
    hostScope.scopeKey,
    hostScope.transportReady,
    hostTransport,
    hostPlugins,
    selectedPluginViewKey,
    pluginSidebarViews,
  ])

  const handleSelectSidebarView = useCallback(
    (value: string) => {
      if (!hostScope.transportReady || !hostTransport) return
      const nextKey = value === DEFAULT_SIDEBAR_VIEW ? null : value
      const next = saveSidebarPluginView(hostScope.scopeKey, nextKey)
      setStoredPluginViews(next)
    },
    [hostScope.scopeKey, hostScope.transportReady, hostTransport]
  )

  const handleSetTagFilter = useCallback((next: TagFilter) => {
    setRawTagFilter(next)
    saveTagFilter(next)
  }, [])

  const closeViewOptions = useCallback(() => setViewOptionsOpen(false), [])

  const handleSetShowCompleted = useCallback((value: boolean) => {
    setShowCompleted(value)
    saveShowCompleted(value)
  }, [])

  const handleSetShowAssistant = useCallback((value: boolean) => {
    setShowAssistant(value)
    saveShowAssistant(value)
  }, [])

  const handleSetShowWorktrees = useCallback((value: boolean) => {
    setShowWorktrees(value)
    saveShowWorktrees(value)
  }, [])

  const handleSetShowRecent = useCallback((value: boolean) => {
    setShowRecent(value)
    saveShowRecent(value)
  }, [])

  const handleSetNavItem = useCallback(
    (id: SidebarNavItemId, visible: boolean) => {
      setNavItems((prev) => {
        const next = { ...prev, [id]: visible }
        saveNavItemVisibility(next)
        return next
      })
    },
    []
  )

  const handleSetSortMode = useCallback((value: string) => {
    const mode: SidebarSortMode = value === "updated" ? "updated" : "created"
    setSortMode(mode)
    saveSortMode(mode)
  }, [])

  // Nudge one section up/down a slot. `moveSectionInOrder` returns the SAME
  // array when the move would fall off an end, so a clamped nudge neither
  // re-renders the list nor rewrites localStorage.
  const handleMoveSection = useCallback(
    (id: SidebarSectionId, delta: number) => {
      setSectionOrder((prev) => {
        const next = moveSectionInOrder(prev, id, delta)
        if (next !== prev) saveSectionOrder(next)
        return next
      })
    },
    []
  )

  const handleToggleExpandAll = useCallback(() => {
    if (allExpanded) {
      listRef.current?.collapseAll()
      setAllExpanded(false)
    } else {
      listRef.current?.expandAll()
      setAllExpanded(true)
    }
  }, [allExpanded])

  const handleNewConversation = useCallback(() => {
    // On mobile the sidebar is a Drawer overlay — close it so the new
    // conversation is visible (mirrors tapping a conversation card, which the
    // list wrapper already closes on).
    if (isMobile) toggle()
    // Starting a conversation always returns to the conversation workspace (in
    // case a route like Automations was taking over the content region).
    openConversations()
    // Defense-in-depth: with no active folder (e.g. a cold start that recovered
    // to nothing, or all folders closed) fall back to folderless chat mode
    // rather than no-op, so this entry point is never a dead end.
    if (!activeFolder) {
      openChatModeTab()
      return
    }
    openNewConversationTab(activeFolder.id, activeFolder.path)
  }, [
    activeFolder,
    openChatModeTab,
    openNewConversationTab,
    openConversations,
    isMobile,
    toggle,
  ])

  if (!isOpen) return null

  return (
    <aside className="@container/sidebar flex h-full min-h-0 flex-col overflow-hidden text-sidebar-foreground select-none">
      <div
        className={cn(
          "flex h-10 shrink-0 items-center gap-2 pr-2",
          // Desktop: the fixed left window-chrome overlay (reserved below) owns
          // the top-left, so drop the header's own left padding. Off-image the
          // divider is border-border/50, matching the conversation / file detail
          // headers. But the sidebar sits on a FROSTED surface (ws-surface-sidebar)
          // while those headers sit on the transparent canvas: with a workspace
          // background image on, a border-border/50 hairline washes out against the
          // frosted shade, so it takes the boosted `ws-chrome-border` (like the
          // frosted status bar) to stay legible. Mobile (Drawer): keep the original
          // title padding + a full-strength divider — mobile is unchanged.
          isMobile
            ? "border-b border-border pl-4"
            : "border-b border-border/50 ws-chrome-border pl-0"
        )}
      >
        {isMobile ? (
          <div className="flex min-w-0 items-center gap-4">
            <h2 className="truncate text-[0.875rem] font-bold tracking-[-0.00625rem] text-sidebar-foreground">
              {t("title")}
            </h2>
          </div>
        ) : (
          // Reserve exactly the fixed left overlay's width so the view controls
          // clear it; the empty reserved space is a window-drag region.
          <div
            data-tauri-drag-region
            className="h-full shrink-0"
            style={{ width: leftReserve }}
          />
        )}
        {/* Draggable filler between the two clusters — the header is the
            window's top edge, so its empty space must move the window. */}
        <div data-tauri-drag-region className="h-full min-w-0 flex-1" />
        <div className="flex items-center gap-0.5">
          {!activePluginSidebarView && (
            <>
              {/* Locate the active conversation in the list below (moved here from
                  the conversation detail header). Always shown, leading the header
                  cluster. The sidebar is unmounted while collapsed, so `listRef` is
                  live whenever this button is visible. */}
              <Button
                variant="ghost"
                size="icon"
                className="h-6 w-6 shrink-0 text-muted-foreground"
                onClick={() => listRef.current?.scrollToActive()}
                title={t("locateActiveConversation")}
                aria-label={t("locateActiveConversation")}
              >
                <Crosshair aria-hidden="true" className="h-3.5 w-3.5" />
              </Button>
              {/* Expand/collapse-all is an icon-only header button on every
                  viewport (it used to be a labelled row inside the view-options
                  menu on desktop): it acts on the list right now instead of storing
                  a display preference, so it does not belong among that menu's
                  settings rows — and it took two clicks there. The icon itself
                  states the direction, hence label-free with a tooltip. */}
              <Button
                variant="ghost"
                size="icon"
                className="h-6 w-6 shrink-0 text-muted-foreground"
                onClick={handleToggleExpandAll}
                title={toggleExpandLabel}
                aria-label={toggleExpandLabel}
              >
                {allExpanded ? (
                  <ListChevronsDownUp
                    aria-hidden="true"
                    className="h-3.5 w-3.5"
                  />
                ) : (
                  <ListChevronsUpDown
                    aria-hidden="true"
                    className="h-3.5 w-3.5"
                  />
                )}
              </Button>
            </>
          )}
          <DropdownMenu
            open={viewOptionsOpen}
            onOpenChange={setViewOptionsOpen}
          >
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className="h-6 w-6 shrink-0 text-muted-foreground"
                title={viewOptionsLabel}
                aria-label={viewOptionsLabel}
              >
                {/* An eye, not a funnel: the menu as a whole decides what the
                    list shows and in what order. Its one filter, by tags, wears
                    the funnel on its own row, and a filter that is on announces
                    itself in the strip above the list. */}
                <Eye aria-hidden="true" className="h-3.5 w-3.5" />
              </Button>
            </DropdownMenuTrigger>
            {/* Wider than the shared `min-w-48`: the section-order rows carry a
                position chip and two move buttons beside the name, and the menu
                clips overflow-x — 48 would start truncating longer localized
                section names. */}
            <DropdownMenuContent align="end" className="min-w-56">
              {pluginSidebarViews.length > 0 && (
                <>
                  <DropdownMenuLabel>{t("sidebarView")}</DropdownMenuLabel>
                  <DropdownMenuRadioGroup
                    value={activePluginSidebarView?.key ?? DEFAULT_SIDEBAR_VIEW}
                    onValueChange={handleSelectSidebarView}
                  >
                    <DropdownMenuRadioItem value={DEFAULT_SIDEBAR_VIEW}>
                      {t("sidebarViewConversations")}
                    </DropdownMenuRadioItem>
                    {pluginSidebarViews.map((view) => (
                      <DropdownMenuRadioItem
                        key={view.key}
                        value={view.key}
                        title={`${view.pluginName} · ${view.title}`}
                      >
                        <span className="truncate">{view.title}</span>
                      </DropdownMenuRadioItem>
                    ))}
                  </DropdownMenuRadioGroup>
                  <DropdownMenuSeparator />
                </>
              )}
              {/* Five groups: what the list shows → which nav rows exist →
                  which tabs the window shows → how the list is sorted → how its
                  sections are stacked. The first group is the tag filter plus
                  the list toggles, and those and the nav rows are hover-opened
                  submenus rather than inline blocks. The two inventories are
                  set-and-forget on/off sets, six checkboxes between them, and
                  inlining all six left a fifteen-row menu with Sort by /
                  Section order — the two settings people actually come back for
                  — stranded at the bottom of it. The tag filter, which people
                  come back for too, leads the menu instead: it is a whole panel
                  (search, match mode, tag list) that only a submenu has room
                  for. Sort by and Section order stay inline: a pair of radios
                  and a ranked list read wrong behind another hop, and the order
                  rows need this menu's width. Tabs-follow-folder is one inline
                  checkbox: a single switch, and the sidebar is where it is used
                  (clicking a folder header then selects that folder's tabs).
                  Every option keeps the menu open on select (the default is to
                  close): this menu is a settings panel, not a command list, and
                  flipping two of them used to cost two round trips through the
                  trigger. The one action it used to carry — expand/collapse
                  all — is now a header button of its own. */}
              <SidebarTagFilterSubmenu
                filter={tagFilter}
                onChange={handleSetTagFilter}
                onCloseMenu={closeViewOptions}
              />
              <DropdownMenuSub>
                <DropdownMenuSubTrigger>
                  <MessagesSquare className="text-muted-foreground" />
                  {t("listOptions")}
                </DropdownMenuSubTrigger>
                {/* No width override: unlike the root content — held at exactly
                    `min-w-56` and clipping overflow-x — the sub-content grows to
                    fit its rows, which is the headroom these three (the longest
                    labels in the menu) want. */}
                <DropdownMenuSubContent>
                  <DropdownMenuCheckboxItem
                    checked={showCompleted}
                    onCheckedChange={handleSetShowCompleted}
                    onSelect={(event) => event.preventDefault()}
                  >
                    {t("showCompleted")}
                  </DropdownMenuCheckboxItem>
                  <DropdownMenuCheckboxItem
                    checked={showAssistant}
                    onCheckedChange={handleSetShowAssistant}
                    onSelect={(event) => event.preventDefault()}
                  >
                    {t("showAssistant")}
                  </DropdownMenuCheckboxItem>
                  <DropdownMenuCheckboxItem
                    checked={showWorktrees}
                    onCheckedChange={handleSetShowWorktrees}
                    onSelect={(event) => event.preventDefault()}
                  >
                    {t("showWorktrees")}
                  </DropdownMenuCheckboxItem>
                  <DropdownMenuCheckboxItem
                    checked={showRecent}
                    onCheckedChange={handleSetShowRecent}
                    onSelect={(event) => event.preventDefault()}
                  >
                    {t("showRecent")}
                  </DropdownMenuCheckboxItem>
                </DropdownMenuSubContent>
              </DropdownMenuSub>
              <DropdownMenuSub>
                <DropdownMenuSubTrigger>
                  <Menu className="text-muted-foreground" />
                  {t("navigationItems")}
                </DropdownMenuSubTrigger>
                {/* Driven by the id list itself, so a route added there can
                    never ship a row without its toggle. Each id doubles as its
                    message key. Hiding one only drops the sidebar shortcut: the
                    status bar's quick-actions menu still reaches every route, so
                    no choice here can strand the user on a page. */}
                <DropdownMenuSubContent>
                  {SIDEBAR_NAV_ITEM_IDS.map((id) => {
                    const Icon = NAV_ITEM_ICONS[id]
                    return (
                      <DropdownMenuCheckboxItem
                        key={id}
                        checked={isNavItemVisible(navItems, id)}
                        onCheckedChange={(value) => handleSetNavItem(id, value)}
                        onSelect={(event) => event.preventDefault()}
                      >
                        <Icon className="text-muted-foreground" />
                        {t(id)}
                      </DropdownMenuCheckboxItem>
                    )
                  })}
                </DropdownMenuSubContent>
              </DropdownMenuSub>
              <DropdownMenuSeparator />
              <DropdownMenuCheckboxItem
                checked={tabsFollowFolder}
                onCheckedChange={setTabsFollowFolder}
                onSelect={(event) => event.preventDefault()}
                title={t("tabsFollowFolderHint")}
              >
                <FolderSync className="text-muted-foreground" />
                {t("tabsFollowFolder")}
              </DropdownMenuCheckboxItem>
              <DropdownMenuSeparator />
              <DropdownMenuLabel>{t("sortBy")}</DropdownMenuLabel>
              <DropdownMenuRadioGroup
                value={sortMode}
                onValueChange={handleSetSortMode}
              >
                <DropdownMenuRadioItem
                  value="created"
                  onSelect={(event) => event.preventDefault()}
                >
                  {t("sortByCreatedAt")}
                </DropdownMenuRadioItem>
                <DropdownMenuRadioItem
                  value="updated"
                  onSelect={(event) => event.preventDefault()}
                >
                  {t("sortByUpdatedAt")}
                </DropdownMenuRadioItem>
              </DropdownMenuRadioGroup>
              <DropdownMenuSeparator />
              <DropdownMenuLabel>{t("sectionOrder")}</DropdownMenuLabel>
              <SidebarSectionOrderControl
                order={sectionOrder}
                onMove={handleMoveSection}
                hiddenSections={hiddenSections}
              />
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </div>

      {/* Fixed actions above the scrollable list. `shrink-0` keeps them pinned —
          they never scroll with the conversation list. Rows are `rounded-full`
          like the conversation pills, and the icon/text geometry matches the
          folder header: a 0.875rem icon + 0.875rem label at a 0.4375rem gap, with
          the row's pl-[0.4375rem] (atop the container's px-1.5) placing the icon
          center on the same 0.875rem rail axis as the folder/conversation icons in
          the list below. Each row is a `group` so its shortcut hint reveals on
          hover / keyboard focus. */}
      <div className="flex shrink-0 flex-col gap-0.5 px-1.5 pt-1.5">
        <SidebarNavButton
          icon={SquarePen}
          label={t("newChat")}
          onClick={handleNewConversation}
          trailing={
            newConversationShortcutLabel ? (
              <kbd className={SHORTCUT_BADGE_CLASS}>
                {newConversationShortcutLabel}
              </kbd>
            ) : null
          }
        />
        {/* Search is deliberately NOT a row here: it moved to the fixed top-left
            window chrome (`LeftEdgeChrome`, plus the mobile `FolderTitleBar`),
            which — unlike this sidebar — never unmounts, so the button survives
            a collapse. ⌘K still works from anywhere. */}
        {/* Each route row can be switched off from the view-options menu's
            "Navigation items" group — for a workspace that never uses one of
            them, this block is pure noise above the list. The routes stay
            reachable from the status bar's quick-actions menu either way.
            They all close the mobile Drawer on the way out, like tapping a
            conversation card (handled by the list wrapper below) — otherwise the
            page they just opened stays hidden behind the sidebar. */}
        {isNavItemVisible(navItems, "automations") && (
          <SidebarNavButton
            icon={Zap}
            label={t("automations")}
            active={routeId === "automations"}
            onClick={() => {
              if (isMobile) toggle()
              setRoute("automations")
            }}
            trailing={
              unseenFailures > 0 ? (
                <span className="ml-auto inline-flex h-[0.9375rem] min-w-[0.9375rem] shrink-0 items-center justify-center rounded-full bg-destructive/15 px-1 font-mono text-[0.625rem] font-medium leading-none text-destructive">
                  {unseenFailures}
                </span>
              ) : null
            }
          />
        )}
        {isNavItemVisible(navItems, "tasks") && (
          <SidebarNavButton
            icon={ListTodo}
            label={t("tasks")}
            active={routeId === "tasks"}
            onClick={() => {
              if (isMobile) toggle()
              setRoute("tasks")
            }}
            trailing={
              attentionCount > 0 ? (
                // Attention (not failure): tasks waiting on the user — primary
                // tint like the shortcut chips, not destructive.
                <span className="ml-auto inline-flex h-[0.9375rem] min-w-[0.9375rem] shrink-0 items-center justify-center rounded-full bg-primary/10 px-1 font-mono text-[0.625rem] font-medium leading-none text-primary">
                  {attentionCount}
                </span>
              ) : null
            }
          />
        )}
        {isNavItemVisible(navItems, "forge") && (
          <SidebarNavButton
            icon={LayoutTemplate}
            label={t("forge")}
            active={routeId === "forge"}
            onClick={() => {
              if (isMobile) toggle()
              setRoute("forge")
            }}
          />
        )}
        {isNavItemVisible(navItems, "canvas") && (
          <SidebarNavButton
            icon={MapIcon}
            label={t("canvas")}
            active={routeId === "canvas"}
            onClick={() => {
              if (isMobile) toggle()
              // Coming from elsewhere returns to the canvas that was open;
              // clicking it again from inside one goes up to the list — the
              // route's own home, like re-tapping an active tab.
              if (routeId === "canvas") {
                useCanvasBoardsStore.getState().closeBoard()
              }
              setRoute("canvas")
            }}
          />
        )}
        {isNavItemVisible(navItems, "harness") && (
          <SidebarNavButton
            icon={DraftingCompass}
            label={t("harness")}
            hint={t("harnessHint")}
            active={routeId === "harness"}
            onClick={() => {
              if (isMobile) toggle()
              // Opens on the section the page was last on: which one that is
              // lives in HarnessViewProvider, not in the route.
              setRoute("harness")
            }}
            trailing={
              harnessUpdates > 0 ? (
                // Updates waiting (not a failure): the To-dos chip's primary
                // tint.
                <HarnessUpdatesBadge
                  count={harnessUpdates}
                  className="ml-auto"
                />
              ) : null
            }
          />
        )}
        {headerPluginItems.length > 0 && (
          <div
            data-testid="sidebar-plugin-header"
            className="flex max-h-40 shrink-0 flex-col gap-0.5 overflow-y-auto"
          >
            {headerPluginItems.map((item) => {
              const isActive =
                routeId === "pluginScreen" &&
                pluginScreen?.pluginId === item.pluginId &&
                pluginScreen?.screenId === item.screenId
              return (
                <SidebarNavButton
                  key={item.key}
                  icon={Puzzle}
                  label={item.title}
                  tooltip={`${item.pluginName} · ${item.title}`}
                  active={isActive}
                  placement="header"
                  onClick={() => {
                    if (isMobile) toggle()
                    if (openPluginScreen) {
                      openPluginScreen({
                        pluginId: item.pluginId,
                        screenId: item.screenId,
                      })
                    } else {
                      setRoute("pluginScreen")
                    }
                  }}
                />
              )
            })}
          </div>
        )}
      </div>

      {/* On mobile, clicking a conversation card auto-closes the Drawer */}
      <div
        className="flex flex-col flex-1 min-h-0 overflow-hidden pt-1.5"
        onClick={
          isMobile && !activePluginSidebarView
            ? (e) => {
                const target = e.target as HTMLElement
                // A conversation card, or an assistant on its group's row
                // (`data-pa-roster-bot`, its set-up row too).
                if (
                  target.closest(
                    "[data-conversation-id], [data-pa-roster-bot], [data-pa-roster-setup]"
                  )
                ) {
                  toggle()
                }
              }
            : undefined
        }
      >
        {activePluginSidebarView ? (
          <div
            data-testid="sidebar-plugin-view"
            data-plugin-id={activePluginSidebarView.pluginId}
            data-sidebar-view-id={activePluginSidebarView.id}
            className="flex min-h-0 flex-1 flex-col overflow-hidden px-1.5 pb-1.5"
          >
            <div className="mb-1.5 flex shrink-0 items-center justify-between gap-2 px-1.5">
              <span
                className="min-w-0 truncate text-xs font-medium text-muted-foreground"
                title={`${activePluginSidebarView.pluginName} · ${activePluginSidebarView.title}`}
              >
                {activePluginSidebarView.title}
              </span>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                onClick={() => handleSelectSidebarView(DEFAULT_SIDEBAR_VIEW)}
                title={t("backToConversations")}
                aria-label={t("backToConversations")}
                className="h-6 shrink-0 px-1.5 text-xs text-muted-foreground hover:text-foreground"
              >
                <MessagesSquare
                  aria-hidden="true"
                  className="mr-1 h-3 w-3 shrink-0"
                />
                <span className="truncate">
                  {t("sidebarViewConversations")}
                </span>
              </Button>
            </div>
            <HostPluginSurface
              key={`${hostScope.scopeKey}:${activePluginSidebarView.key}`}
              pluginId={activePluginSidebarView.pluginId}
              title={activePluginSidebarView.title}
              context={{
                type: "sidebarView",
                id: activePluginSidebarView.id,
                folderId: activeFolder?.id ?? null,
              }}
              autoResize={false}
              className="h-full min-h-0 flex-1 rounded-lg border-border/60"
            />
          </div>
        ) : (
          <>
            <SidebarTagFilterBar
              filter={tagFilter}
              onChange={handleSetTagFilter}
            />
            <SidebarConversationList
              ref={listRef}
              showCompleted={showCompleted}
              showAssistant={showAssistant}
              showWorktrees={showWorktrees}
              showRecent={showRecent}
              sortMode={sortMode}
              sectionOrder={sectionOrder}
              tagFilter={tagFilter}
            />
          </>
        )}
      </div>

      {footerPluginItems.length > 0 && (
        <div
          data-testid="sidebar-plugin-footer"
          className="flex max-h-40 shrink-0 flex-col gap-0.5 overflow-y-auto border-t border-border/50 ws-chrome-border px-1.5 py-1.5"
        >
          {footerPluginItems.map((item) => {
            const isActive =
              routeId === "pluginScreen" &&
              pluginScreen?.pluginId === item.pluginId &&
              pluginScreen?.screenId === item.screenId
            return (
              <SidebarNavButton
                key={item.key}
                icon={Puzzle}
                label={item.title}
                tooltip={`${item.pluginName} · ${item.title}`}
                active={isActive}
                placement="footer"
                onClick={() => {
                  if (isMobile) toggle()
                  if (openPluginScreen) {
                    openPluginScreen({
                      pluginId: item.pluginId,
                      screenId: item.screenId,
                    })
                  } else {
                    setRoute("pluginScreen")
                  }
                }}
              />
            )
          })}
        </div>
      )}
    </aside>
  )
}
