"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react"
import { flushSync } from "react-dom"
import {
  ChevronDown,
  ChevronsUp,
  CircleCheckBig,
  ListFilter,
  Search,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentGuide } from "@/components/agents/agent-guide"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Skeleton } from "@/components/ui/skeleton"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  useStoppedConversations,
  waitsUntil,
} from "@/stores/conversation-stops-store"
import { useConversationTagsStore } from "@/stores/conversation-tags-store"
import {
  markTurnsRead,
  refreshInbox,
  useInboxStore,
} from "@/stores/inbox-store"

import {
  MOBILE_GUTTER,
  MOBILE_ICON,
  MOBILE_SECTION_COUNT,
  MOBILE_SECTION_HEADING,
} from "../mobile-metrics"
import { useMobileLayout } from "../mobile-layout"
import {
  useMobileLocationSelect,
  useMobileNavActions,
} from "../mobile-navigator"
import { MOBILE_HEADER_BUTTON, MobileTabHeader } from "../mobile-tab-header"
import { MobileTerminalButton } from "../mobile-terminal-drawer"
import {
  MobileConversationRow,
  type ConversationRowData,
} from "../rows/conversation-row"
import { ConversationRowMenu } from "../rows/conversation-row-menu"
import { ROW_TIME_GROUPS, rowTimeGroupOf } from "../rows/row-time"
import { useSharedNow } from "../use-shared-now"
import { ConversationsFilterSheet } from "./conversations-filter-sheet"
import {
  EMPTY_CONVERSATIONS_FILTER,
  buildConversationsSections,
  countConversationsScopes,
  isConversationsFilterActive,
  loadConversationsFilter,
  pruneConversationsFilter,
  saveConversationsFilter,
  type ConversationsFilter,
  type ConversationsScope,
} from "./conversations-model"

const TIME_GROUP_KEYS = {
  today: "timeGroupToday",
  yesterday: "timeGroupYesterday",
  previous7Days: "timeGroupPrevious7Days",
  previous30Days: "timeGroupPrevious30Days",
  older: "timeGroupOlder",
} as const

/** How many of the past conversations "Recent" shows at first, and how many
 *  more each "show more" adds — and what "reset" goes back to. */
const RECENT_PAGE = 20

/** The tab's gutter, its title's (`mobile-metrics`): the headings and the
 *  rows all start and end on it. */
const GUTTER = MOBILE_GUTTER

/** A round button under "Recent". */
const MORE_BUTTON =
  "inline-flex h-8 items-center gap-1.5 rounded-4xl bg-muted px-3.5 text-[0.8125rem] font-medium text-muted-foreground active:bg-muted/70"

/** Each heading holds to the top while its section scrolls under it, until
 *  the next one's takes its place. */
const HEADING = cn(MOBILE_SECTION_HEADING, "sticky top-0 z-10")

function SectionHeading({
  children,
  action,
}: {
  children: ReactNode
  action?: ReactNode
}) {
  return (
    <div className={HEADING}>
      {children}
      {action ? <span className="ms-auto">{action}</span> : null}
    </div>
  )
}

const SKELETON_TITLES = ["w-3/5", "w-2/5", "w-1/2", "w-3/4", "w-2/5", "w-3/5"]

/** Rows to come, where the rows will be (`MobileConversationRow`). */
function RowsSkeleton() {
  return (
    <div aria-hidden className="pt-10">
      {SKELETON_TITLES.map((width, i) => (
        <div key={i} className="flex items-center gap-3 px-4 py-2.5">
          <Skeleton className="size-9 shrink-0 rounded-lg" />
          <div className="flex min-w-0 flex-1 flex-col gap-2">
            <Skeleton className={cn("h-3.5", width)} />
            <Skeleton className="h-3 w-1/4" />
          </div>
        </div>
      ))}
    </div>
  )
}

/**
 * The first tab: the pinned conversations, then what waits on you, what
 * runs and the turns that ended unseen (the inbox summary's live groups),
 * then every other conversation in reach, most recent first, by day. The
 * filter narrows it to the chats or one project and to tags, and lists the
 * completed ones, left out otherwise. A row opens its conversation; a long
 * press, its menu. Nothing is approved from here: the request cards stay
 * the conversation's own.
 */
export function ConversationsScreen() {
  const t = useTranslations("Mobile")
  const tSidebar = useTranslations("Folder.sidebar")
  const tSearch = useTranslations("ConversationSearch.phone")
  // The moves alone, and the one thing of the place it marks (below): kept
  // behind another tab, it does not render again on every navigation.
  const { push, openSearch } = useMobileNavActions()
  const summary = useInboxStore((s) => s.summary)
  const failed = useInboxStore((s) => s.failed)
  const readThrough = useInboxStore((s) => s.readThrough)
  const stops = useStoppedConversations()
  const conversations = useAppWorkspaceStore((s) => s.conversations)
  const conversationsHydrated = useAppWorkspaceStore(
    (s) => s.conversationsHydrated
  )
  // The conversations did not load, and none are known from before.
  const conversationsFailed = useAppWorkspaceStore(
    (s) => s.conversationsError !== null && s.conversations.length === 0
  )
  const refreshConversations = useAppWorkspaceStore(
    (s) => s.refreshConversations
  )
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const folders = useAppWorkspaceStore((s) => s.folders)
  const foldersHydrated = useAppWorkspaceStore((s) => s.foldersHydrated)
  const tagsById = useConversationTagsStore((s) => s.tagsById)
  const tagsHydrated = useConversationTagsStore((s) => s.hydrated)
  const now = useSharedNow()

  const [storedFilter, setStoredFilter] = useState<ConversationsFilter>(
    EMPTY_CONVERSATIONS_FILTER
  )
  useEffect(() => {
    // After mount: the static page has no storage to read.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setStoredFilter(loadConversationsFilter())
  }, [])
  const filter = useMemo(
    () =>
      foldersHydrated
        ? pruneConversationsFilter(
            storedFilter,
            allFolders,
            tagsHydrated ? new Set(tagsById.keys()) : null
          )
        : storedFilter,
    [storedFilter, allFolders, foldersHydrated, tagsById, tagsHydrated]
  )
  const setFilter = useCallback((next: ConversationsFilter) => {
    setStoredFilter(next)
    saveConversationsFilter(next)
  }, [])

  const [pinsClosed, setPinsClosed] = useState(false)
  const [recentShown, setRecentShown] = useState(RECENT_PAGE)
  const [filterOpen, setFilterOpen] = useState(false)
  const [menuRow, setMenuRow] = useState<ConversationRowData | null>(null)

  const openFolderIds = useMemo(
    () => new Set(folders.map((f) => f.id)),
    [folders]
  )
  const sections = useMemo(
    () =>
      buildConversationsSections({
        items: summary?.items ?? [],
        conversations,
        allFolders,
        openFolderIds,
        filter,
        readThrough,
      }),
    [summary, conversations, allFolders, openFolderIds, filter, readThrough]
  )
  // The filter sheet's counts: every conversation a scope would list —
  // worked out while the sheet is open.
  const { showCompleted } = filter
  const counts = useMemo(
    () =>
      filterOpen
        ? countConversationsScopes(
            buildConversationsSections({
              items: summary?.items ?? [],
              conversations,
              allFolders,
              openFolderIds,
              filter: { ...EMPTY_CONVERSATIONS_FILTER, showCompleted },
              readThrough,
            }),
            allFolders
          )
        : null,
    [
      filterOpen,
      summary,
      conversations,
      allFolders,
      openFolderIds,
      showCompleted,
      readThrough,
    ]
  )
  const countOf = useCallback(
    (scope: ConversationsScope) => {
      if (!counts) return 0
      if (scope.kind === "all") return counts.all
      if (scope.kind === "chat") return counts.chat
      return counts.byFolder.get(scope.folderId) ?? 0
    },
    [counts]
  )

  const open = useCallback(
    (row: ConversationRowData) => push({ v: "conv", id: row.id }),
    [push]
  )
  const closeMenu = useCallback(() => setMenuRow(null), [])
  // The conversation open beside the list (a wide screen), marked in it.
  const compact = useMobileLayout() === "compact"
  const selectedId = useMobileLocationSelect(({ view }) =>
    !compact && view?.v === "conv" ? view.id : null
  )
  const rows = (list: readonly ConversationRowData[]) => (
    <ul>
      {list.map((row) => (
        <MobileConversationRow
          key={row.id}
          row={row}
          onOpen={open}
          onMenu={setMenuRow}
          selected={row.id === selectedId}
          waitsUntil={waitsUntil(stops[row.id])}
        />
      ))}
    </ul>
  )

  const markAllRead = () => {
    // The unread among the past ones too: the inbox lists only so many, and
    // the next of them would take the place of the ones just read.
    const turns = [...sections.unread, ...sections.recent].flatMap((row) =>
      row.unread && row.turnEndedAt != null
        ? [{ id: row.id, turnEndedAt: row.turnEndedAt }]
        : []
    )
    markTurnsRead(turns).catch(() =>
      toast.error(t("conversations.markReadFailed"))
    )
  }

  const filtered = isConversationsFilterActive(filter)

  const live = {
    needs: sections.needs,
    running: sections.running,
    unread: sections.unread,
  }
  const anything =
    sections.pinned.length +
      sections.needs.length +
      sections.running.length +
      sections.unread.length +
      sections.recent.length >
    0

  // "Recent", by day.
  const recent = sections.recent.slice(0, recentShown)
  const recentLeft = Math.max(0, sections.recent.length - recentShown)
  const recentGroups = ROW_TIME_GROUPS.map((group) => ({
    group,
    rows: recent.filter((row) => rowTimeGroupOf(row.at, now) === group),
  })).filter((g) => g.rows.length > 0)

  const liveSection = (
    key: "needs" | "running" | "unread",
    title: string,
    action?: ReactNode
  ) =>
    live[key].length > 0 ? (
      <section key={key} aria-label={title}>
        <SectionHeading action={action}>
          {title}
          <span className={MOBILE_SECTION_COUNT}>{live[key].length}</span>
        </SectionHeading>
        {rows(live[key])}
      </section>
    ) : null

  const loadFailed = (
    <div className="flex flex-col items-center gap-3 px-6 py-16 text-center text-sm text-muted-foreground">
      <p>{t("conversations.loadFailed")}</p>
      <Button
        size="sm"
        variant="secondary"
        onClick={() => {
          void refreshInbox()
          if (conversationsFailed) void refreshConversations()
        }}
      >
        {t("conversations.retry")}
      </Button>
    </div>
  )

  let body: ReactNode
  if (summary === null && failed) {
    body = loadFailed
  } else if (summary === null || (!anything && !conversationsHydrated)) {
    // Nothing to show until both have come: "no conversations" before the
    // list has is only a flash of something untrue.
    body = <RowsSkeleton />
  } else {
    body = (
      <>
        {sections.pinned.length > 0 ? (
          <section aria-label={t("conversations.groups.pinned")}>
            <button
              type="button"
              aria-expanded={!pinsClosed}
              onClick={() => setPinsClosed((v) => !v)}
              // A heading's place and type (`SectionHeading`), as a button.
              className={cn(HEADING, "w-full")}
            >
              {t("conversations.groups.pinned")}
              <span className={MOBILE_SECTION_COUNT}>
                {sections.pinned.length}
              </span>
              <ChevronDown
                aria-hidden
                className={cn(
                  "ms-auto mb-0.5 size-4 shrink-0 transition-transform",
                  pinsClosed && "-rotate-90 rtl:rotate-90"
                )}
              />
            </button>
            {pinsClosed ? null : rows(sections.pinned)}
          </section>
        ) : null}
        {liveSection("needs", t("conversations.groups.needs_you"))}
        {liveSection("running", t("conversations.groups.running"))}
        {liveSection(
          "unread",
          t("conversations.groups.unread"),
          <button
            type="button"
            onClick={markAllRead}
            className="text-[0.8125rem] font-medium text-muted-foreground active:text-foreground"
          >
            {t("conversations.markAllRead")}
          </button>
        )}
        {recentGroups.length > 0 ? (
          <section aria-label={t("conversations.groups.recent")}>
            <SectionHeading>{t("conversations.groups.recent")}</SectionHeading>
            {recentGroups.map(({ group, rows: list }) => (
              <div key={group}>
                <h3
                  className={cn(
                    "pt-2 pb-0.5 text-xs font-medium text-muted-foreground/80",
                    GUTTER
                  )}
                >
                  {tSidebar(TIME_GROUP_KEYS[group])}
                </h3>
                {rows(list)}
              </div>
            ))}
            {/* As the desktop's sidebar: another page while there are
                more, and back to the first page once more than it is
                shown. */}
            {recentLeft > 0 || recentShown > RECENT_PAGE ? (
              <div
                className={cn(
                  "flex flex-wrap justify-center gap-2 py-3",
                  GUTTER
                )}
              >
                {recentLeft > 0 ? (
                  <button
                    type="button"
                    onClick={() => setRecentShown((n) => n + RECENT_PAGE)}
                    className={MORE_BUTTON}
                  >
                    <ChevronDown className="size-3.5" aria-hidden />
                    {tSidebar("showMoreRecent", { count: recentLeft })}
                  </button>
                ) : null}
                {recentShown > RECENT_PAGE ? (
                  <button
                    type="button"
                    onClick={() => setRecentShown(RECENT_PAGE)}
                    className={MORE_BUTTON}
                  >
                    <ChevronsUp className="size-3.5" aria-hidden />
                    {tSidebar("resetRecentLimit", { count: RECENT_PAGE })}
                  </button>
                ) : null}
              </div>
            ) : null}
          </section>
        ) : null}
        {/* Nothing yet, and no agent to start with: how to get one, as on a
            new conversation's screen. Beside a list it is in the screen next
            to it (`MobileEmptyDetail`). */}
        {compact &&
        !anything &&
        !filtered &&
        !conversationsFailed &&
        !sections.hiddenCompleted ? (
          <AgentGuide className="mx-4 mt-3 w-auto" />
        ) : null}
        {conversationsFailed ? (
          loadFailed
        ) : anything ? null : (
          <div className="flex flex-col items-center gap-2 px-10 py-16 text-center text-sm text-muted-foreground">
            <CircleCheckBig className="size-8 opacity-40" aria-hidden />
            <p>
              {/* Not "none yet" when there are some, only completed. */}
              {filtered || sections.hiddenCompleted > 0
                ? t("conversations.emptyFiltered")
                : t("conversations.empty")}
            </p>
          </div>
        )}
      </>
    )
  }

  return (
    <>
      <MobileTabHeader
        title={t("tabs.conversations")}
        actions={
          <>
            <button
              type="button"
              aria-label={tSearch("title")}
              // Its box is there, with the focus, before the tap is over:
              // iOS brings up the keyboard only for a focus given within it.
              onClick={() => flushSync(openSearch)}
              className={MOBILE_HEADER_BUTTON}
            >
              <Search className={MOBILE_ICON} aria-hidden />
            </button>
            <MobileTerminalButton />
            <button
              type="button"
              aria-label={t("filter.title")}
              onClick={() => setFilterOpen(true)}
              className={MOBILE_HEADER_BUTTON}
            >
              <ListFilter className={MOBILE_ICON} aria-hidden />
              {filtered ? (
                <span
                  aria-hidden
                  className="absolute end-2.5 top-2.5 size-[0.4375rem] rounded-full bg-primary"
                />
              ) : null}
            </button>
          </>
        }
      />
      <ScrollArea className="min-h-0 flex-1">
        <div className="pb-[var(--mobile-tabbar-inset,1rem)]">{body}</div>
      </ScrollArea>
      <ConversationsFilterSheet
        open={filterOpen}
        onOpenChange={setFilterOpen}
        filter={filter}
        onChange={setFilter}
        countOf={countOf}
      />
      <ConversationRowMenu row={menuRow} onClose={closeMenu} />
    </>
  )
}
