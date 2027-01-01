"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { PhoneAskDock } from "@/components/conversations/ask-conversation-panel"
import { StackedAskPanel } from "@/components/conversations/ask-panel-slot"
import { ConversationTabView } from "@/components/conversations/conversation-detail-panel"
import { ConversationReadMarker } from "@/components/conversations/conversation-read-marker"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import {
  useConnectionStore,
  type ConnectionStoreApi,
} from "@/contexts/acp-connections-context"
import { useOptionalTerminalContext } from "@/contexts/terminal-context"
import { useElementWidth } from "@/hooks/use-element-width"
import { useReleaseEditing } from "@/hooks/use-release-editing"
import { personalAgentConversationTarget } from "@/lib/api"
import { remPx } from "@/lib/root-rem"
import { leafIds } from "@/lib/tab-group-layout"
import { subscribeTabQueuedWork, tabHasQueuedWork } from "@/lib/tab-queued-work"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"
import {
  isConversationDeleted,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { useTabActions, useTabStore, type TabItem } from "@/stores/tab-store"

import { MOBILE_TOGGLE_FILES_EVENT, useMobileLayout } from "../mobile-layout"
import type { MobileView } from "../mobile-location"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTopBar } from "../mobile-top-bar"
import { MobileConversationTopBar } from "./mobile-conversation-top-bar"
import { MobileFilesColumn } from "./mobile-files-drawer"
import { useConversationHaptics } from "./use-conversation-haptics"

/** How many conversations stay open (connected, scrolled where they were)
 *  behind the one on screen. */
export const MOBILE_KEPT_CONVERSATIONS = 3

/** The width a conversation's screen needs to pin "files & changes" beside
 *  it: the column, and the conversation's own reading width. */
const PIN_FILES_MIN_REM = 56
const FILES_PINNED_KEY = "codeg:mobile-files-pinned"

function loadFilesPinned(): boolean {
  try {
    return window.localStorage.getItem(FILES_PINNED_KEY) !== "0"
  } catch {
    return true
  }
}

function saveFilesPinned(pinned: boolean): void {
  try {
    if (pinned) window.localStorage.removeItem(FILES_PINNED_KEY)
    else window.localStorage.setItem(FILES_PINNED_KEY, "0")
  } catch {
    // Not remembered: pinned again on the next visit.
  }
}

/** What a view asks of the host: a conversation by id, or a draft. */
type HostTarget =
  | { kind: "conv"; id: number }
  | { kind: "new"; folderId: number | null; chat: boolean }

function targetOf(view: MobileView | null): HostTarget | null {
  if (view?.v === "conv") return { kind: "conv", id: view.id }
  if (view?.v === "new")
    return { kind: "new", folderId: view.folderId, chat: view.chat }
  return null
}

/** A draft view's address for a draft tab. */
export function draftViewOf(tab: TabItem): MobileView {
  return tab.isChat || tab.folderId == null
    ? { v: "new", folderId: null, chat: true }
    : { v: "new", folderId: tab.folderId, chat: false }
}

function keyOf(target: HostTarget | null): string | null {
  if (target === null) return null
  return target.kind === "conv"
    ? `conv:${target.id}`
    : `new:${target.chat ? "chat" : target.folderId}`
}

/** The draft tab a draft view got, by the view's key. */
interface VisitDraft {
  key: string
  tabId: string
}

/** The tab a view shows: its conversation's, or — for a draft view — the
 *  draft this visit got (wherever the composer has since moved it). `null`
 *  while it is not open yet: nothing is shown then, rather than the tab that
 *  happens to be active. */
function shownTabOf(
  target: HostTarget | null,
  targetKey: string | null,
  tabs: readonly TabItem[],
  visitDraft: VisitDraft | null
): TabItem | null {
  if (target === null) return null
  if (target.kind === "conv")
    return tabs.find((tab) => tab.conversationId === target.id) ?? null
  if (visitDraft === null || visitDraft.key !== targetKey) return null
  return tabs.find((tab) => tab.id === visitDraft.tabId) ?? null
}

/** A tab the host may close by itself: a conversation (a draft's text goes
 *  with its tab) with nothing in flight — no turn running, no connection or
 *  first send under way, no message waiting in its queue. */
function closableTab(tab: TabItem, connections: ConnectionStoreApi): boolean {
  if (tab.conversationId == null) return false
  if (tabHasQueuedWork(tab.id)) return false
  if (connections.getConnectPending(tab.id)) return false
  const conn = connections.getConnection(tab.id)
  if (conn?.selectorsLocked) return false
  return conn?.status !== "prompting" && conn?.status !== "connecting"
}

/**
 * The phone's conversations (plan §1.1, §6.3): the desktop's own
 * `ConversationTabView`, one per local tab, the same component and props as
 * `renderTabWrapper` gives it — queueing, steering, export and the composer
 * are the desktop's code. Mounted for as long as the phone UI is: going back
 * to a tab root keeps the conversation connected and where it was. Of the
 * conversations no longer shown, the {@link MOBILE_KEPT_CONVERSATIONS} most
 * recent stay open; an older one is closed once nothing is in flight in it
 * (until then it stays, over the count).
 *
 * `shown`: the layer is on screen (a conversation or draft view);
 * `covered`: a file viewer is over it, so the conversation is not seen.
 *
 * With the room for it (a tablet), "files & changes" is pinned beside the
 * conversation rather than a drawer over it, unless the person unpinned it
 * (remembered on this device).
 */
export function MobileConversationHost({
  view,
  shown,
  covered = false,
}: {
  view: MobileView | null
  shown: boolean
  covered?: boolean
}) {
  const t = useTranslations("Mobile.conversation")
  const nav = useMobileNavigator()
  const connections = useConnectionStore()
  const tabs = useTabStore((s) => s.tabs)
  const activeTabId = useTabStore((s) => s.activeTabId)
  const groupOf = useTabStore((s) => s.groupOf)
  const groupLayout = useTabStore((s) => s.groupLayout)
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const foldersHydrated = useAppWorkspaceStore((s) => s.foldersHydrated)
  const {
    openTab,
    switchTab,
    closeTab,
    openNewConversationTab,
    openChatModeTab,
  } = useTabActions()

  const target = targetOf(view)
  const targetKey = keyOf(target)
  // The draft this visit got: what it shows, and whose binding moves the
  // address on. Forgotten when the visit ends: a draft bound later belongs
  // to no view.
  const [visitDraft, setVisitDraft] = useState<VisitDraft | null>(null)
  // A draft a conversation screen turned into (see below), for the draft
  // view that replaces it to take as it is.
  const adopt = useRef<VisitDraft | null>(null)
  // The screen being left on purpose (← / its conversation deleted).
  const leaving = useRef<string | null>(null)

  // Open (or bring forward) what the view asks for, once the folders are in
  // (a draft needs its folder; a conversation, its working directory).
  useEffect(() => {
    if (target === null || !foldersHydrated) return
    let cancelled = false
    const offs: (() => void)[] = []
    const stop = () => {
      cancelled = true
      for (const off of offs) off()
      setVisitDraft(null)
    }
    const key = targetKey as string

    if (target.kind === "conv") {
      const id = target.id
      const st = useTabStore.getState()
      const open = st.tabs.find((tab) => tab.conversationId === id)
      if (open) {
        if (st.activeTabId !== open.id) switchTab(open.id)
        return stop
      }
      const known = useAppWorkspaceStore
        .getState()
        .conversations.find((c) => c.id === id)
      if (known) {
        openTab(
          known.folder_id,
          id,
          known.agent_type as AgentType,
          true,
          known.title ?? undefined
        )
        return stop
      }
      // A sub-session, or a row the list has not loaded.
      personalAgentConversationTarget(id)
        .then((found) => {
          if (cancelled) return
          openTab(
            found.folder_id,
            found.conversation_id,
            found.agent_type,
            true,
            found.title ?? undefined
          )
        })
        .catch((err) => {
          if (cancelled) return
          console.warn("[MobileConversationHost] open failed:", err)
          toast.error(t("notFound"))
          nav.back()
        })
      return stop
    }

    // A draft: in a folder, or a folderless chat. A draft whose first send
    // is still being admitted is about to become that conversation — and the
    // store would hand it out (retargeted) as this visit's draft. Wait for it
    // to bind (or fail back into a draft) first.
    const openDraft = () => {
      if (cancelled) return
      const adopted = adopt.current
      adopt.current = null
      if (
        adopted?.key === key &&
        useTabStore
          .getState()
          .tabs.some(
            (tab) => tab.id === adopted.tabId && tab.conversationId == null
          )
      ) {
        setVisitDraft(adopted)
        return
      }
      const sending = useTabStore
        .getState()
        .tabs.find(
          (tab) =>
            tab.conversationId == null &&
            connections.getConnection(tab.id)?.selectorsLocked === true
        )
      if (sending) {
        const off = connections.subscribeKey(sending.id, () => {
          if (connections.getConnection(sending.id)?.selectorsLocked) return
          off()
          // Out of the store's notification.
          queueMicrotask(openDraft)
        })
        offs.push(off)
        return
      }
      if (target.chat || target.folderId == null) {
        setVisitDraft({ key, tabId: openChatModeTab().tabId })
        return
      }
      const folder = useAppWorkspaceStore
        .getState()
        .allFolders.find((f) => f.id === target.folderId)
      if (!folder) {
        toast.error(t("folderNotFound"))
        nav.back()
        return
      }
      setVisitDraft({
        key,
        tabId: openNewConversationTab(folder.id, folder.path).tabId,
      })
    }
    openDraft()
    return stop
    // Keyed by the view, not the objects re-made each render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [targetKey, foldersHydrated])

  // A draft sent its first message: from here on it is that conversation.
  useEffect(() => {
    if (visitDraft === null || visitDraft.key !== targetKey) return
    if (view?.v !== "new") return
    const bound = tabs.find(
      (tab) => tab.id === visitDraft.tabId
    )?.conversationId
    if (bound == null) return
    nav.replace({ v: "conv", id: bound })
  }, [tabs, visitDraft, targetKey, view?.v, nav])

  // A conversation on screen whose tab something else closed — its load
  // failed and "new session" put a draft in its place: the screen follows
  // to that draft, or goes back when there is none. Deleted (from its row in
  // the list beside it, or by another client), it goes back: the draft that
  // happens to be active is not its stand-in.
  const convId = view?.v === "conv" ? view.id : null
  const convTabSeen = useRef<string | null>(null)
  // Whether it has been deleted — a primitive, so the host renders again
  // when that changes, not on every change to some conversation's status.
  // (A deletion lands in the store's tombstones as the store notifies.)
  const convDeleted = useAppWorkspaceStore(
    () => convId !== null && isConversationDeleted(convId)
  )
  useEffect(() => {
    if (convId === null || targetKey === null) {
      convTabSeen.current = null
      return
    }
    if (
      isConversationDeleted(convId) &&
      leaving.current !== targetKey &&
      (convTabSeen.current === targetKey ||
        tabs.some((tab) => tab.conversationId === convId))
    ) {
      convTabSeen.current = null
      leaving.current = targetKey
      nav.back()
      return
    }
    if (tabs.some((tab) => tab.conversationId === convId)) {
      convTabSeen.current = targetKey
      return
    }
    if (convTabSeen.current !== targetKey) return
    convTabSeen.current = null
    if (leaving.current === targetKey) return
    const st = useTabStore.getState()
    const active = st.tabs.find((tab) => tab.id === st.activeTabId)
    if (!active || active.conversationId != null) {
      nav.back()
      return
    }
    const next = draftViewOf(active)
    adopt.current = { key: keyOf(targetOf(next)) as string, tabId: active.id }
    nav.replace(next)
  }, [tabs, convDeleted, convId, targetKey, nav])
  useEffect(() => {
    if (leaving.current !== targetKey) leaving.current = null
  }, [targetKey])
  const leave = () => {
    leaving.current = targetKey
    nav.back()
  }

  // Most recently active first.
  const recent = useRef<string[]>([])
  useEffect(() => {
    if (activeTabId === null) return
    recent.current = [
      activeTabId,
      ...recent.current.filter((id) => id !== activeTabId),
    ]
  }, [activeTabId])

  // Close what is past the kept few — now, and whenever one of them settles.
  useEffect(() => {
    let scheduled = false
    const evict = () => {
      scheduled = false
      const st = useTabStore.getState()
      const order = recent.current.filter((id) =>
        st.tabs.some((tab) => tab.id === id)
      )
      for (const tab of st.tabs) if (!order.includes(tab.id)) order.push(tab.id)
      recent.current = order
      order.slice(MOBILE_KEPT_CONVERSATIONS).forEach((id) => {
        const tab = st.tabs.find((x) => x.id === id)
        if (!tab || id === st.activeTabId) return
        if (closableTab(tab, connections))
          closeTab(id, { recordForReopen: false })
      })
    }
    // Never from inside another store's notification.
    const schedule = () => {
      if (scheduled) return
      scheduled = true
      queueMicrotask(evict)
    }
    schedule()
    const offs = [
      subscribeTabQueuedWork(schedule),
      ...tabs.map((tab) => connections.subscribeKey(tab.id, schedule)),
    ]
    return () => {
      for (const off of offs) off()
    }
  }, [tabs, activeTabId, connections, closeTab])

  const firstLeaf = leafIds(groupLayout)[0] ?? ""
  const shownTab = shownTabOf(target, targetKey, tabs, visitDraft)
  const onConversation = shown && !covered
  useConversationHaptics(shown ? (shownTab?.id ?? null) : null)
  // Room to pin "files & changes" beside the conversation: the screen's own
  // width (a list beside it, put away or not), never on a phone.
  const compact = useMobileLayout() === "compact"
  const [hostRef, hostWidth] = useElementWidth<HTMLDivElement>()
  // The rem's pixels (the interface zoom) read again only when the width
  // changes — a zoom changes the rem-sized widths around it too — not on
  // every render.
  const canPin = useMemo(
    () => !compact && hostWidth >= remPx(PIN_FILES_MIN_REM),
    [compact, hostWidth]
  )
  const [pinPref, setPinPref] = useState(true)
  useEffect(() => {
    // After mount: the static page has no storage to read.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setPinPref(loadFilesPinned())
  }, [])
  const setPinned = useCallback((pinned: boolean) => {
    setPinPref(pinned)
    saveFilesPinned(pinned)
  }, [])
  // On the screen, a file viewer over it or not (one opened from the
  // column): it stays.
  const pinnedShown = canPin && pinPref && shown && shownTab !== null
  // "Files & changes", a drawer over the conversation shown (no room to pin
  // it): while it is up the conversation under it is not "seen" (its read
  // marker). It is that conversation's: another shown, or the screen left,
  // closes it — and so does the room to pin it.
  const [files, setFiles] = useState<{ tabId: string } | null>(null)
  const filesOpen =
    files !== null && onConversation && !canPin && files.tabId === shownTab?.id
  if (files !== null && !filesOpen) setFiles(null)
  // The aux-panel shortcut (a tablet's keyboard): pinned or not, or the
  // drawer open or shut.
  const shownTabId = onConversation ? (shownTab?.id ?? null) : null
  useEffect(() => {
    if (shownTabId === null) return
    const toggle = () => {
      if (canPin) setPinned(!pinPref)
      else setFiles((open) => (open ? null : { tabId: shownTabId }))
    }
    window.addEventListener(MOBILE_TOGGLE_FILES_EVENT, toggle)
    return () => window.removeEventListener(MOBILE_TOGGLE_FILES_EVENT, toggle)
  }, [shownTabId, canPin, pinPref, setPinned])

  // The terminal's sheet over it: not seen either, whatever ends meanwhile.
  const terminalOpen = useOptionalTerminalContext()?.isOpen ?? false

  const hideFiles = useCallback(() => setFiles(null), [])
  const workingDirOf = (tab: TabItem) =>
    tab.workingDir ??
    allFolders.find((f) => f.id === tab.folderId)?.path ??
    null

  return (
    <div ref={hostRef} className="flex h-full min-h-0">
      <PhoneAskDock
        parentId={onConversation ? (shownTab?.conversationId ?? null) : null}
        onReveal={hideFiles}
      >
        <StackedAskPanel open>
          <div className="flex h-full min-h-0 flex-col">
            {shownTab ? (
              <MobileConversationTopBar
                tab={shownTab}
                workingDir={workingDirOf(shownTab)}
                onBack={leave}
                filesOpen={filesOpen}
                onFilesOpenChange={(open) =>
                  setFiles(open ? { tabId: shownTab.id } : null)
                }
                filesPinned={canPin ? pinPref : null}
                onFilesPinnedChange={setPinned}
              />
            ) : (
              <MobileTopBar title="" onBack={leave} />
            )}
            <div className="relative min-h-0 flex-1 overflow-hidden">
              {tabs.map((tab) => {
                const visible = onConversation && tab.id === shownTab?.id
                const folderPath = allFolders.find(
                  (f) => f.id === tab.folderId
                )?.path
                return (
                  <HostedTab key={tab.id} visible={visible}>
                    <ConversationTabView
                      tabId={tab.id}
                      conversationId={tab.conversationId}
                      agentType={tab.agentType}
                      workingDir={tab.workingDir ?? folderPath}
                      isActive={tab.id === activeTabId}
                      showActiveFlow={false}
                      reloadSignal={0}
                      groupId={groupOf[tab.id] ?? firstLeaf}
                      isVisible={visible}
                    />
                    {visible &&
                    !filesOpen &&
                    !terminalOpen &&
                    tab.conversationId != null ? (
                      <ConversationReadMarker
                        conversationId={tab.conversationId}
                      />
                    ) : null}
                  </HostedTab>
                )
              })}
            </div>
          </div>
        </StackedAskPanel>
        {/* Both the files sheet and the pinned navigator open in the same
            row under the active conversation. */}
        {pinnedShown && shownTab ? (
          <MobileFilesColumn
            workingDir={workingDirOf(shownTab)}
            onClose={() => setPinned(false)}
          />
        ) : null}
      </PhoneAskDock>
    </div>
  )
}

/** One of the conversations kept open: the one on screen, or out of sight
 *  with its size and its scroll position. */
function HostedTab({
  visible,
  children,
}: {
  visible: boolean
  children: ReactNode
}) {
  const ref = useRef<HTMLDivElement | null>(null)
  useReleaseEditing(ref, !visible)
  return (
    <div
      ref={ref}
      className={cn(
        visible
          ? "h-full"
          : "conversation-tab-hidden pointer-events-none invisible absolute inset-0"
      )}
    >
      <OverlayHostHiddenProvider hidden={!visible}>
        {children}
      </OverlayHostHiddenProvider>
    </div>
  )
}
