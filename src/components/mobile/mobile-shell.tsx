"use client"

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react"

import { phoneSettingsSectionOf } from "@/components/settings/settings-catalog"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { useAssistantsBadge } from "@/components/personal-agent/use-assistants-badge"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { usePrimaryAgent } from "@/contexts/personal-agent-context"
import { useReleaseEditing } from "@/hooks/use-release-editing"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { matchShortcutEvent } from "@/lib/keyboard-shortcuts"
import { DESKTOP_UI_PATH } from "@/lib/mobile-ui"
import { setMobileSettingsOpener } from "@/lib/mobile-settings-opener"
import { isDesktop } from "@/lib/platform"
import { cn } from "@/lib/utils"
import { useInboxStore } from "@/stores/inbox-store"

import { MobileConversationHost } from "./conversation/mobile-conversation-host"
import {
  MobileFileViewer,
  useMobileFileViewerOpen,
} from "./conversation/mobile-file-viewer"
import { ConversationsScreen } from "./conversations/conversations-screen"
import { InboxSync } from "./conversations/inbox-sync"
import { MobileDeepLink } from "./mobile-deep-link"
import { MobileDetailPaneProvider } from "./mobile-detail-pane"
import { MobileEmptyDetail } from "./mobile-empty-detail"
import {
  MOBILE_TOGGLE_FILES_EVENT,
  MobileLayoutProvider,
  effectiveTabOf,
  useMobileLayout,
  useMobileLayoutQuery,
} from "./mobile-layout"
import { MobileRouteBridge } from "./mobile-route-bridge"
import {
  MOBILE_TABS,
  mobileHref,
  type MobileTab,
  type MobileView,
} from "./mobile-location"
import {
  MobileNavigatorProvider,
  mobileEntryDepth,
  useMobileNavActions,
  useMobileNavigator,
} from "./mobile-navigator"
import { MOBILE_TAB_BAR_INSET, MobileTabBar } from "./mobile-tab-bar"
import { MobileTabRail } from "./mobile-tab-rail"
import {
  MobileTerminalDrawer,
  useMobileTerminalActions,
} from "./mobile-terminal-drawer"
import { MobileSearchScreen } from "./search/mobile-search-screen"
import { sourceSub } from "./settings/agents/agent-levels"
import { MobileSettingsScreen } from "./settings/mobile-settings-screen"
import { MobileSettingsSectionScreen } from "./settings/mobile-settings-section-screen"
import { useKeyboardInset } from "./use-keyboard-inset"
import { useSideStrip } from "./use-side-strip"
import { MobileAssistantChatScreen } from "./workbench/mobile-assistant-chat-screen"
import { MobileAssistantScreen } from "./workbench/mobile-assistant-screen"
import { MobileExtensionHost } from "./workbench/mobile-extension-host"
import { MobileTaskSettingsScreen } from "./workbench/mobile-task-settings-screen"
import { MobileTasksScreen } from "./workbench/mobile-tasks-screen"
import { MobileWorkbenchScreen } from "./workbench/mobile-workbench-screen"

/**
 * The phone UI (`/mobile`): four tab roots and one pushed screen above them.
 * The tab bar floats over the roots' lists (`--mobile-tabbar-inset` is the
 * room a list leaves under its last row); a pushed screen has none.
 *
 * On a wider screen (`useMobileLayout`) the same screens sit side by side:
 * the tab's list, and beside it the screen it opened — the conversation, the
 * assistant, the page — with the bar at the list's foot, or the tabs on a
 * rail along the start edge. The tasks have no list: their page takes the
 * width, its settings over it.
 *
 * The search takes the place of the conversations' list, tab bar and all, on
 * a phone and in the list's column alike.
 *
 * On a phone whose status bar runs down one side (`useSideStrip`), the tabs
 * stand in that strip instead, in every layout and over a pushed screen too:
 * nothing else can go there.
 *
 * A tab root is mounted the first time it is shown and then kept, hidden —
 * its list's scroll position and anything it loaded survive a trip to
 * another tab. Each layer sits in an `OverlayHostHiddenProvider`, so what a
 * hidden one portals stops painting and a conversation behind another screen
 * is not "seen" (`ConversationReadMarker`). The layers stay where they are
 * in the tree in every layout — a turn of the device moves them, never
 * mounts them again (a conversation stays connected).
 */
export function MobileShell() {
  useEffect(() => {
    // The desktop app has no phone UI (`prefersMobileUi`): an address that
    // brought a window here anyway goes on to the workspace, query and all.
    if (isDesktop()) {
      window.location.replace(DESKTOP_UI_PATH + window.location.search)
    }
  }, [])
  const layout = useMobileLayoutQuery()
  return (
    <MobileLayoutProvider layout={layout}>
      <MobileNavigatorProvider>
        <MobileShellLayout />
        <MobileTerminalDrawer />
        <MobileDeepLink />
        <MobileSettingsOpener />
        <MobileRouteBridge />
        <InboxSync />
      </MobileNavigatorProvider>
    </MobileLayoutProvider>
  )
}

/**
 * "Open Settings" while the phone UI is here (`openSettingsWindow`, and a
 * page leading to another): there is no Settings window to open, so the
 * page is pushed over what is shown — back returns to it — with the agent
 * asked for (or one of its connections) opened on the agents page. A page the
 * phone leaves out (the keyboard shortcuts), one hidden here or one it does
 * not know opens the Settings tab itself.
 */
function MobileSettingsOpener() {
  const { push, switchTab } = useMobileNavActions()
  useEffect(() => {
    return setMobileSettingsOpener(({ section, agentType, source }) => {
      const id = phoneSettingsSectionOf(section ?? null)
      if (id === null) {
        switchTab("settings")
        return
      }
      const agent = id === "agents" ? agentType || null : null
      push({
        v: "settings",
        section: id,
        sub: agent && source ? sourceSub(agent, source) : agent,
      })
    })
  }, [push, switchTab])
  return null
}

/** The list beside a screen put away, remembered on this device. */
const LIST_HIDDEN_KEY = "codeg:mobile-list-hidden"

function loadListHidden(): boolean {
  try {
    return window.localStorage.getItem(LIST_HIDDEN_KEY) === "1"
  } catch {
    return false
  }
}

function saveListHidden(hidden: boolean): void {
  try {
    if (hidden) window.localStorage.setItem(LIST_HIDDEN_KEY, "1")
    else window.localStorage.removeItem(LIST_HIDDEN_KEY)
  } catch {
    // Not remembered: the list is back on the next visit.
  }
}

function MobileShellLayout() {
  useKeyboardInset()
  const strip = useSideStrip()
  const layout = useMobileLayout()
  const compact = layout === "compact"
  const nav = useMobileNavigator()
  const { view } = nav.location
  // The tab whose list is shown: the address's on a phone; side by side,
  // the one the screen beside it belongs to.
  const shownTab = effectiveTabOf(nav.location, layout)
  const conversationsBadge = useInboxStore((s) => s.summary?.counts.badge ?? 0)
  const { needsOwner, snapshot } = usePrimaryAgent()
  const assistants = useAssistantsBadge(
    snapshot?.agent?.id ?? null,
    snapshot?.status.unseen ?? 0,
    needsOwner
  )
  const assistantBadge =
    assistants.unreadBots > 0 ? assistants.unreadBots : assistants.needsOwner
  const badges = {
    conversations: conversationsBadge,
    assistant: assistantBadge,
  }
  // The roots shown so far, kept mounted from then on. Adjusted during
  // render (not in an effect) so a tab is never painted empty first.
  const [visited, setVisited] = useState<ReadonlySet<MobileTab>>(
    () => new Set([shownTab])
  )
  if (!visited.has(shownTab)) setVisited(new Set(visited).add(shownTab))
  // Mounted for as long as the address has it, under what is opened from it:
  // its words, its results and where they were scrolled to are there on the
  // way back.
  const searchOpen = nav.location.search === true
  const searchShown = searchOpen && shownTab === "conversations"
  const onConversation = view?.v === "conv" || view?.v === "new"
  const onExtension = view?.v === "page" && view.route === "extension"
  // A file opened from the screen on top covers it — a conversation under
  // it is not "seen" (its read marker) while it does.
  const viewerOpen = useMobileFileViewerOpen(
    view !== null,
    mobileHref(nav.location)
  )
  const [hostMounted, setHostMounted] = useState(() => onConversation)
  if (!hostMounted && onConversation) setHostMounted(true)

  // Side by side, a screen beside its tab's list (not the tasks, whose page
  // has none): the list can be put away, while there is a screen to take
  // its room — with nothing picked, the list is the only way in.
  const besideList = !compact && shownTab !== "tasks"
  const [listHiddenPref, setListHiddenPref] = useState(false)
  useEffect(() => {
    // After mount: the static page has no storage to read.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setListHiddenPref(loadListHidden())
  }, [])
  const listHidden = besideList && view !== null && listHiddenPref
  const toggleList = useCallback(() => {
    const next = !listHidden
    setListHiddenPref(next)
    saveListHidden(next)
  }, [listHidden])
  const pane = useMemo(
    () => (besideList ? { listHidden, toggleList } : null),
    [besideList, listHidden, toggleList]
  )

  // "New conversation": a draft above the tab shown — the tab stays
  // selected under it, and back returns to it.
  const { activeFolder } = useActiveFolder()
  const activeFolderId =
    activeFolder?.kind === "regular" ? activeFolder.id : null
  const { push } = nav
  const newConversation = useCallback(
    () =>
      push(
        activeFolderId == null
          ? { v: "new", folderId: null, chat: true }
          : { v: "new", folderId: activeFolderId, chat: false }
      ),
    [push, activeFolderId]
  )

  // The workspace's shortcuts that mean something here (a tablet's
  // keyboard): a new conversation, the list, a conversation's files. After
  // whatever handled the key already (a terminal's own).
  const { shortcuts } = useShortcutSettings()
  const {
    available: terminalAvailable,
    toggleTerminalDrawer,
    closeTerminalDrawer,
  } = useMobileTerminalActions()

  // The terminal's sheet stands over every screen: another one brought up
  // under it (a notification tapped, a page's toast), or a page or file
  // opened from a link in it, would be out of sight. Not a draft becoming
  // its conversation once sent (in the same entry; another conversation is
  // pushed above it): that is the screen it was opened over.
  const place = mobileHref(nav.location)
  const placeView = view?.v ?? null
  const lastPlace = useRef<{ place: string; draftAt: number | null } | null>(
    null
  )
  useEffect(() => {
    const was = lastPlace.current
    const depth = mobileEntryDepth()
    lastPlace.current = { place, draftAt: placeView === "new" ? depth : null }
    if (was === null || was.place === place) return
    if (placeView === "conv" && was.draftAt === depth) return
    closeTerminalDrawer()
  }, [place, placeView, closeTerminalDrawer])
  useEffect(() => {
    if (viewerOpen) closeTerminalDrawer()
  }, [viewerOpen, closeTerminalDrawer])

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return
      if (matchShortcutEvent(e, shortcuts.toggle_terminal)) {
        if (!terminalAvailable) return
        e.preventDefault()
        toggleTerminalDrawer()
        return
      }
      if (matchShortcutEvent(e, shortcuts.new_conversation)) {
        e.preventDefault()
        newConversation()
        return
      }
      if (matchShortcutEvent(e, shortcuts.toggle_sidebar)) {
        if (!besideList || view === null) return
        e.preventDefault()
        toggleList()
        return
      }
      if (matchShortcutEvent(e, shortcuts.toggle_aux_panel)) {
        if (!onConversation) return
        e.preventDefault()
        window.dispatchEvent(new Event(MOBILE_TOGGLE_FILES_EVENT))
      }
    }
    document.addEventListener("keydown", onKeyDown)
    return () => document.removeEventListener("keydown", onKeyDown)
  }, [
    shortcuts,
    terminalAvailable,
    toggleTerminalDrawer,
    newConversation,
    besideList,
    view,
    toggleList,
    onConversation,
  ])

  // What is on screen: on a phone, the tab root or the screen over it;
  // side by side, the list (unless put away, or the tasks' settings take
  // the width) and the screen beside it (none beside the tasks' page).
  const tasksOver = !compact && shownTab === "tasks" && view !== null
  const rootsShown = compact ? view === null : !listHidden && !tasksOver
  const detailShown = compact
    ? view !== null
    : shownTab !== "tasks" || view !== null
  const tasksWide = !compact && shownTab === "tasks"
  // The tabs over the list's foot; otherwise they are on a rail.
  const tabsOverList = layout !== "wide" && strip === null

  return (
    <div className="fixed inset-0 flex flex-col overflow-hidden bg-background pt-[var(--safe-top)] pr-[var(--safe-right)] pl-[var(--safe-left)] text-foreground">
      <div className="relative flex min-h-0 flex-1">
        {layout === "wide" && strip === null ? (
          <MobileTabRail
            active={shownTab}
            onSelect={nav.switchTab}
            onNew={newConversation}
            badges={badges}
          />
        ) : null}
        <div
          className={cn(
            compact
              ? "absolute inset-0"
              : cn(
                  "relative min-w-0",
                  tasksWide
                    ? "flex-1"
                    : "w-80 shrink-0 border-e border-border/60 lg:w-[22.5rem]"
                ),
            !compact && !rootsShown && "hidden"
          )}
          style={
            tabsOverList || strip
              ? ({
                  "--mobile-tabbar-inset": strip
                    ? "calc(max(var(--safe-bottom), 1rem) + var(--connection-notice-room, 0px))"
                    : MOBILE_TAB_BAR_INSET,
                } as CSSProperties)
              : undefined
          }
        >
          {MOBILE_TABS.filter((root) => visited.has(root)).map((root) => (
            <Layer
              key={root}
              shown={rootsShown && root === shownTab && !searchShown}
            >
              <MobileTabRoot tab={root} />
            </Layer>
          ))}
          {searchOpen ? (
            <Layer
              shown={rootsShown && searchShown}
              className="pb-[max(var(--safe-bottom),var(--kb-inset,0px))]"
            >
              <MobileSearchScreen />
            </Layer>
          ) : null}
          {tabsOverList && rootsShown && !searchShown ? (
            <MobileTabBar
              active={shownTab}
              onSelect={nav.switchTab}
              onNew={newConversation}
              badges={badges}
              centered={tasksWide}
              iconsOnly={!compact && !tasksWide}
            />
          ) : null}
        </div>
        <div
          className={cn(
            compact ? "absolute inset-0" : "relative min-w-0 flex-1",
            // On a phone it only covers the list: out of sight, with its
            // size (a kept extension page has it still on the way back).
            !detailShown && (compact ? "invisible" : "hidden")
          )}
        >
          <MobileDetailPaneProvider value={pane}>
            {/* The conversations, kept open below whatever is on top (see
                `MobileConversationHost`); on screen for a conversation or a
                draft. Mounted once one has been asked for. */}
            {hostMounted ? (
              <Layer
                shown={onConversation}
                className="pb-[max(var(--safe-bottom),var(--kb-inset,0px))]"
              >
                <MobileConversationHost
                  view={view}
                  shown={onConversation}
                  covered={viewerOpen}
                />
              </Layer>
            ) : null}
            {/* The extensions' pages: one kept alive stays mounted below
                whatever is on top. */}
            <MobileExtensionHost
              view={view}
              className="pb-[max(var(--safe-bottom),var(--kb-inset,0px))]"
            />
            {view && !onConversation && !onExtension ? (
              <Layer
                shown
                className="pb-[max(var(--safe-bottom),var(--kb-inset,0px))]"
              >
                <MobilePushedScreen view={view} />
              </Layer>
            ) : null}
          </MobileDetailPaneProvider>
          {!compact && view === null && shownTab !== "tasks" ? (
            <MobileEmptyDetail tab={shownTab} />
          ) : null}
          {/* Its own ← (back through history), beside a list too. */}
          <MobileFileViewer open={viewerOpen} />
        </div>
      </div>
      {strip ? (
        <MobileTabRail
          active={shownTab}
          onSelect={nav.switchTab}
          onNew={newConversation}
          badges={badges}
          strip={strip}
        />
      ) : null}
    </div>
  )
}

function Layer({
  shown,
  className,
  children,
}: {
  shown: boolean
  className?: string
  children: ReactNode
}) {
  const ref = useRef<HTMLElement | null>(null)
  useReleaseEditing(ref, !shown)
  return (
    <section
      ref={ref}
      hidden={!shown}
      className={cn("absolute inset-0 flex flex-col", className)}
    >
      <OverlayHostHiddenProvider hidden={!shown}>
        {children}
      </OverlayHostHiddenProvider>
    </section>
  )
}

/** A tab's root. Memoised on its tab alone: the shell renders on every
 *  navigation and inbox change, and the roots kept mounted behind it read
 *  what they need themselves — the navigator's moves and the one thing of
 *  the place they mark (`useMobileNavActions`, `useMobileLocationSelect`),
 *  not the whole place — so a hidden one stays as it is. */
const MobileTabRoot = memo(function MobileTabRoot({ tab }: { tab: MobileTab }) {
  if (tab === "conversations") return <ConversationsScreen />
  if (tab === "assistant") return <MobileAssistantScreen />
  if (tab === "tasks") return <MobileTasksScreen />
  return <MobileSettingsScreen />
})

function MobilePushedScreen({ view }: { view: MobileView }) {
  switch (view.v) {
    case "page":
      return <MobileWorkbenchScreen view={view} />
    case "task-settings":
      return <MobileTaskSettingsScreen view={view} />
    case "bot":
      return <MobileAssistantChatScreen view={view} />
    case "settings":
      // Not keyed: a drill-down (`sub`) keeps the page's instance.
      return <MobileSettingsSectionScreen view={view} />
    case "conv":
    case "new":
      // The conversation host's, never pushed here (nor is an extension's
      // page: `MobileExtensionHost`).
      return null
    default: {
      const unhandled: never = view
      return unhandled
    }
  }
}
