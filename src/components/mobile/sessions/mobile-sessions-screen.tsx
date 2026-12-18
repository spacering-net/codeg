"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { SquarePen } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  SidebarConversationList,
  type SidebarConversationTarget,
} from "@/components/conversations/sidebar-conversation-list"
import { useActiveFolder } from "@/contexts/active-folder-context"
import {
  EMPTY_TAG_FILTER,
  pruneTagFilter,
  type TagFilter,
} from "@/lib/conversation-tags"
import {
  DEFAULT_SECTION_ORDER,
  loadSectionOrder,
  loadShowAssistant,
  loadShowCompleted,
  loadShowRecent,
  loadShowWorktrees,
  loadSortMode,
  loadTagFilter,
  type SidebarSectionOrder,
  type SidebarSortMode,
} from "@/lib/sidebar-view-mode-storage"
import { useConversationTagsStore } from "@/stores/conversation-tags-store"

import { useMobileNavigator } from "../mobile-navigator"
import { MobileTopBar } from "../mobile-top-bar"

interface ListPrefs {
  showCompleted: boolean
  showAssistant: boolean
  showWorktrees: boolean
  showRecent: boolean
  sortMode: SidebarSortMode
  sectionOrder: SidebarSectionOrder
  tagFilter: TagFilter
}

// The sidebar's own defaults, until this device's choices are read.
const DEFAULT_PREFS: ListPrefs = {
  showCompleted: false,
  showAssistant: false,
  showWorktrees: true,
  showRecent: true,
  sortMode: "created",
  sectionOrder: DEFAULT_SECTION_ORDER,
  tagFilter: EMPTY_TAG_FILTER,
}

/**
 * The second tab (plan §6.2): the desktop sidebar's conversation list, as
 * it is — sections, folders, pins, tags, its menus — with this device's view
 * choices (made in the desktop layout's view options). A conversation opens
 * as the pushed screen, and "new" opens a draft there, instead of a tab.
 */
export function MobileSessionsScreen() {
  const t = useTranslations("Mobile")
  const nav = useMobileNavigator()
  const { activeFolder } = useActiveFolder()
  const [prefs, setPrefs] = useState<ListPrefs>(DEFAULT_PREFS)
  useEffect(() => {
    // After mount, as the sidebar reads them: the static page has none.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setPrefs({
      showCompleted: loadShowCompleted(),
      showAssistant: loadShowAssistant(),
      showWorktrees: loadShowWorktrees(),
      showRecent: loadShowRecent(),
      sortMode: loadSortMode(),
      sectionOrder: loadSectionOrder(),
      tagFilter: loadTagFilter(),
    })
  }, [])
  const tagsById = useConversationTagsStore((s) => s.tagsById)
  const tagsHydrated = useConversationTagsStore((s) => s.hydrated)
  const tagFilter = useMemo(
    () =>
      tagsHydrated
        ? pruneTagFilter(prefs.tagFilter, tagsById)
        : prefs.tagFilter,
    [prefs.tagFilter, tagsById, tagsHydrated]
  )

  const { push } = nav
  const openConversation = useCallback(
    (target: SidebarConversationTarget) => push({ v: "conv", id: target.id }),
    [push]
  )
  const newConversation = useCallback(
    ({ folderId }: { folderId: number | null }) =>
      push(
        folderId == null
          ? { v: "new", folderId: null, chat: true }
          : { v: "new", folderId, chat: false }
      ),
    [push]
  )

  return (
    <>
      <MobileTopBar
        title={t("tabs.sessions")}
        actions={
          <button
            type="button"
            aria-label={t("conversation.newConversation")}
            onClick={() =>
              newConversation({ folderId: activeFolder?.id ?? null })
            }
            className="inline-flex size-10 items-center justify-center rounded-full text-muted-foreground hover:bg-muted active:bg-muted"
          >
            <SquarePen className="size-5" aria-hidden />
          </button>
        }
      />
      <div className="flex min-h-0 flex-1 flex-col bg-sidebar text-sidebar-foreground">
        <SidebarConversationList
          showCompleted={prefs.showCompleted}
          showAssistant={prefs.showAssistant}
          showWorktrees={prefs.showWorktrees}
          showRecent={prefs.showRecent}
          sortMode={prefs.sortMode}
          sectionOrder={prefs.sectionOrder}
          tagFilter={tagFilter}
          onOpenConversation={openConversation}
          onNewConversation={newConversation}
        />
      </div>
    </>
  )
}
