"use client"

import {
  useCallback,
  useEffect,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { useAssistantsBadge } from "@/components/personal-agent/use-assistants-badge"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { usePrimaryAgent } from "@/contexts/personal-agent-context"
import { DESKTOP_UI_PATH } from "@/lib/mobile-ui"
import { isDesktop } from "@/lib/platform"
import { claimSrnResultFromAddress } from "@/lib/srn-account/web-result"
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
import { MobileRouteBridge } from "./mobile-route-bridge"
import { MOBILE_TABS, type MobileTab, type MobileView } from "./mobile-location"
import { MobileNavigatorProvider, useMobileNavigator } from "./mobile-navigator"
import { MOBILE_TAB_BAR_INSET, MobileTabBar } from "./mobile-tab-bar"
import { MobileTopBar } from "./mobile-top-bar"
import { MobileSettingsScreen } from "./settings/mobile-settings-screen"
import { useKeyboardInset } from "./use-keyboard-inset"
import { MobileAssistantChatScreen } from "./workbench/mobile-assistant-chat-screen"
import { MobileAssistantScreen } from "./workbench/mobile-assistant-screen"
import { MobileTaskSettingsScreen } from "./workbench/mobile-task-settings-screen"
import { MobileTasksScreen } from "./workbench/mobile-tasks-screen"
import { MobileWorkbenchScreen } from "./workbench/mobile-workbench-screen"

/**
 * The phone UI (`/mobile`): four tab roots and one pushed screen above them.
 * The tab bar floats over the roots' lists (`--mobile-tabbar-inset` is the
 * room a list leaves under its last row); a pushed screen has none.
 *
 * A tab root is mounted the first time it is shown and then kept, hidden —
 * its list's scroll position and anything it loaded survive a trip to
 * another tab. Each layer sits in an `OverlayHostHiddenProvider`, so what a
 * hidden one portals stops painting and a conversation behind another screen
 * is not "seen" (`ConversationReadMarker`).
 */
export function MobileShell() {
  useEffect(() => {
    // The desktop app has no phone UI (`prefersMobileUi`): an address that
    // brought a window here anyway goes on to the workspace, query and all.
    if (isDesktop()) {
      window.location.replace(DESKTOP_UI_PATH + window.location.search)
      return
    }
    // A sign-in's result, which the root page carried over from the
    // address, is held (outside React) for the "me" tab's account entry —
    // before the navigator's first `replace` rewrites the address without it.
    claimSrnResultFromAddress()
  }, [])
  return (
    <MobileNavigatorProvider>
      <MobileShellLayout />
      <MobileDeepLink />
      <MobileRouteBridge />
      <InboxSync />
    </MobileNavigatorProvider>
  )
}

function MobileShellLayout() {
  useKeyboardInset()
  const nav = useMobileNavigator()
  const { tab, view } = nav.location
  const conversationsBadge = useInboxStore((s) => s.summary?.counts.badge ?? 0)
  const { needsOwner, snapshot } = usePrimaryAgent()
  const assistants = useAssistantsBadge(
    snapshot?.agent?.id ?? null,
    snapshot?.status.unseen ?? 0,
    needsOwner
  )
  const assistantBadge =
    assistants.unreadBots > 0 ? assistants.unreadBots : assistants.needsOwner
  // The roots shown so far, kept mounted from then on. Adjusted during
  // render (not in an effect) so a tab is never painted empty first.
  const [visited, setVisited] = useState<ReadonlySet<MobileTab>>(
    () => new Set([tab])
  )
  if (!visited.has(tab)) setVisited(new Set(visited).add(tab))
  const onConversation = view?.v === "conv" || view?.v === "new"
  // A file opened from the screen on top covers it — a conversation under
  // it is not "seen" (its read marker) while it does.
  const viewerOpen = useMobileFileViewerOpen(view !== null)
  const [hostMounted, setHostMounted] = useState(() => onConversation)
  if (!hostMounted && onConversation) setHostMounted(true)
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

  return (
    <div className="fixed inset-0 flex flex-col overflow-hidden bg-background pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pl-[env(safe-area-inset-left)] text-foreground">
      <div
        className="relative min-h-0 flex-1"
        style={
          { "--mobile-tabbar-inset": MOBILE_TAB_BAR_INSET } as CSSProperties
        }
      >
        {MOBILE_TABS.filter((root) => visited.has(root)).map((root) => {
          const shown = root === tab && view === null
          return (
            <Layer key={root} shown={shown}>
              <MobileTabRoot tab={root} />
            </Layer>
          )
        })}
        {/* The conversations, kept open below whatever is on top (see
            `MobileConversationHost`); on screen for a conversation or a
            draft. Mounted once one has been asked for. */}
        {hostMounted ? (
          <Layer
            shown={onConversation}
            className="pb-[max(env(safe-area-inset-bottom),var(--kb-inset,0px))]"
          >
            <MobileConversationHost
              view={view}
              shown={onConversation && !viewerOpen}
            />
          </Layer>
        ) : null}
        {view && !onConversation ? (
          <Layer
            shown
            className="pb-[max(env(safe-area-inset-bottom),var(--kb-inset,0px))]"
          >
            <MobilePushedScreen view={view} />
          </Layer>
        ) : null}
        {view === null ? (
          <MobileTabBar
            active={tab}
            onSelect={nav.switchTab}
            onNew={newConversation}
            badges={{
              conversations: conversationsBadge,
              assistant: assistantBadge,
            }}
          />
        ) : null}
        <MobileFileViewer open={viewerOpen} />
      </div>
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
  return (
    <section
      hidden={!shown}
      className={cn("absolute inset-0 flex flex-col", className)}
    >
      <OverlayHostHiddenProvider hidden={!shown}>
        {children}
      </OverlayHostHiddenProvider>
    </section>
  )
}

function MobileTabRoot({ tab }: { tab: MobileTab }) {
  if (tab === "conversations") return <ConversationsScreen />
  if (tab === "assistant") return <MobileAssistantScreen />
  if (tab === "tasks") return <MobileTasksScreen />
  return <MobileSettingsScreen />
}

function MobilePushedScreen({ view }: { view: MobileView }) {
  const nav = useMobileNavigator()
  if (view.v === "page") return <MobileWorkbenchScreen view={view} />
  if (view.v === "task-settings")
    return <MobileTaskSettingsScreen view={view} />
  if (view.v === "bot") return <MobileAssistantChatScreen view={view} />
  return <MobileTopBar title={view.v} onBack={nav.back} />
}
