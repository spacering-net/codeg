import { matchesTagFilter, type TagFilter } from "@/lib/conversation-tags"
import type {
  DbConversationSummary,
  FolderDetail,
  InboxItem,
} from "@/lib/types"

import {
  conversationRowOf,
  type ConversationRowData,
} from "../rows/conversation-row"

/** Which conversations the tab shows: all, the folderless chats, or one
 *  project's (its worktrees' too). */
export type ConversationsScope =
  | { kind: "all" }
  | { kind: "chat" }
  | { kind: "folder"; folderId: number }

export interface ConversationsFilter {
  scope: ConversationsScope
  tagIds: readonly number[]
  /** List the conversations marked completed too. Off unless asked for, as
   *  in the sidebar. */
  showCompleted: boolean
}

export const EMPTY_CONVERSATIONS_FILTER: ConversationsFilter = {
  scope: { kind: "all" },
  tagIds: [],
  showCompleted: false,
}

export interface ConversationsSections {
  pinned: ConversationRowData[]
  needs: ConversationRowData[]
  running: ConversationRowData[]
  /** Turns that ended unseen — cancelled or finished. */
  unread: ConversationRowData[]
  /** Everything else the person can reach, most recently used first. */
  recent: ConversationRowData[]
  /** How many more there are, left out for being completed. */
  hiddenCompleted: number
}

/** Whether the filter narrows the list (completed ones left out is how the
 *  list is, not a choice of the person's). */
export function isConversationsFilterActive(
  filter: ConversationsFilter
): boolean {
  return filter.scope.kind !== "all" || filter.tagIds.length > 0
}

/** The kinds of conversation a person opens from a list: not an assistant's
 *  own, a loop's, or one another agent started (that is in the menu of the
 *  conversation that did). */
function listedKind(kind: string | undefined): boolean {
  return kind === "regular" || kind === "chat"
}

/** The root project of `folderId`: a worktree belongs to its repository. */
function rootFolderId(
  folderId: number,
  folders: ReadonlyMap<number, FolderDetail>
): number {
  return folders.get(folderId)?.parent_id ?? folderId
}

function inScope(
  row: ConversationRowData,
  scope: ConversationsScope,
  folders: ReadonlyMap<number, FolderDetail>
): boolean {
  if (scope.kind === "all") return true
  if (scope.kind === "chat") return row.isChat
  return !row.isChat && rootFolderId(row.folderId, folders) === scope.folderId
}

/** `list` latest first by the time `timeOf` gives — each one parsed once,
 *  not twice per comparison. */
function latestFirst<T>(list: readonly T[], timeOf: (x: T) => string): T[] {
  return list
    .map((x) => ({ x, at: Date.parse(timeOf(x)) }))
    .sort((a, b) => b.at - a.at)
    .map(({ x }) => x)
}

/**
 * The conversations tab's groups: the pinned conversations first (whatever they are
 * doing — their badge says it), then what waits on the person, what runs,
 * what ended unseen (the inbox summary's live groups), and last everything
 * else in reach, most recently used first. A conversation is in one group
 * only; the filter narrows all of them. Completed ones are left out unless
 * the filter shows them — but never a pinned one (the pin wins, as in the
 * sidebar), nor one that waits on the person or still runs.
 */
export function buildConversationsSections({
  items,
  conversations,
  allFolders,
  openFolderIds,
  filter,
  readThrough,
}: {
  items: readonly InboxItem[]
  conversations: readonly DbConversationSummary[]
  allFolders: readonly FolderDetail[]
  /** The folders open in the workspace: a closed one's conversations are
   *  out of reach, as in the sidebar. */
  openFolderIds: ReadonlySet<number>
  filter: ConversationsFilter
  /** The turns marked read here (the inbox store's). */
  readThrough: ReadonlyMap<number, number>
}): ConversationsSections {
  const folders = new Map(allFolders.map((f) => [f.id, f]))
  const byId = new Map(conversations.map((c) => [c.id, c]))
  const itemById = new Map(items.map((i) => [i.conversation_id, i]))
  const tagFilter: TagFilter = { tagIds: filter.tagIds, mode: "any" }
  const passes = (
    row: ConversationRowData,
    conv: DbConversationSummary | undefined
  ) =>
    inScope(row, filter.scope, folders) &&
    (filter.tagIds.length === 0 ||
      (conv != null && matchesTagFilter(conv, tagFilter)))

  const sections: ConversationsSections = {
    pinned: [],
    needs: [],
    running: [],
    unread: [],
    recent: [],
    hiddenCompleted: 0,
  }
  const hides = (row: ConversationRowData) => {
    if (filter.showCompleted || !row.completed) return false
    sections.hiddenCompleted += 1
    return true
  }

  const pinned = latestFirst(
    conversations.filter(
      (c) => c.pinned_at != null && c.parent_id == null && listedKind(c.kind)
    ),
    (c) => c.pinned_at!
  )
  const taken = new Set<number>()
  for (const conv of pinned) {
    taken.add(conv.id)
    const row = conversationRowOf(
      conv,
      itemById.get(conv.id),
      readThrough.get(conv.id)
    )
    if (row && passes(row, conv)) sections.pinned.push(row)
  }

  for (const item of items) {
    if (taken.has(item.conversation_id)) continue
    taken.add(item.conversation_id)
    const conv = byId.get(item.conversation_id)
    const row = conversationRowOf(
      conv,
      item,
      readThrough.get(item.conversation_id)
    )
    if (!row || !passes(row, conv)) continue
    if (item.bucket === "needs_you") sections.needs.push(row)
    else if (item.bucket === "running") sections.running.push(row)
    else if (!hides(row)) sections.unread.push(row)
  }
  sections.unread.sort((a, b) => (b.at ?? 0) - (a.at ?? 0))

  const recent = latestFirst(
    conversations.filter(
      (c) =>
        !taken.has(c.id) &&
        c.parent_id == null &&
        listedKind(c.kind) &&
        (c.kind === "chat" || openFolderIds.has(c.folder_id))
    ),
    (c) => c.updated_at
  )
  for (const conv of recent) {
    const row = conversationRowOf(conv, undefined, readThrough.get(conv.id))
    if (row && passes(row, conv) && !hides(row)) sections.recent.push(row)
  }
  return sections
}

/** A stored filter, kept only as far as it still means something: a
 *  project that is gone widens to all, tags that are gone drop out. */
export function pruneConversationsFilter(
  filter: ConversationsFilter,
  allFolders: readonly FolderDetail[],
  tagIds: ReadonlySet<number> | null
): ConversationsFilter {
  const scope =
    filter.scope.kind === "folder" &&
    !allFolders.some(
      (f) =>
        f.id === (filter.scope as { folderId: number }).folderId &&
        f.kind === "regular"
    )
      ? EMPTY_CONVERSATIONS_FILTER.scope
      : filter.scope
  const kept =
    tagIds === null
      ? filter.tagIds
      : filter.tagIds.filter((id) => tagIds.has(id))
  if (scope === filter.scope && kept.length === filter.tagIds.length)
    return filter
  return { ...filter, scope, tagIds: kept }
}

const STORAGE_KEY = "codeg:mobile-conversations-filter"

/** The filter this device last chose. */
export function loadConversationsFilter(): ConversationsFilter {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY)
    if (!raw) return EMPTY_CONVERSATIONS_FILTER
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== "object") return EMPTY_CONVERSATIONS_FILTER
    const { scope, tagIds, showCompleted } = parsed as Record<string, unknown>
    let readScope: ConversationsScope = EMPTY_CONVERSATIONS_FILTER.scope
    if (scope && typeof scope === "object") {
      const s = scope as Record<string, unknown>
      if (s.kind === "chat") readScope = { kind: "chat" }
      else if (
        s.kind === "folder" &&
        typeof s.folderId === "number" &&
        Number.isSafeInteger(s.folderId)
      )
        readScope = { kind: "folder", folderId: s.folderId }
    }
    const readTags = Array.isArray(tagIds)
      ? tagIds.filter(
          (id): id is number =>
            typeof id === "number" && Number.isSafeInteger(id)
        )
      : []
    return {
      scope: readScope,
      tagIds: readTags,
      showCompleted: showCompleted === true,
    }
  } catch {
    return EMPTY_CONVERSATIONS_FILTER
  }
}

export function saveConversationsFilter(filter: ConversationsFilter): void {
  try {
    if (isConversationsFilterActive(filter) || filter.showCompleted)
      window.localStorage.setItem(STORAGE_KEY, JSON.stringify(filter))
    else window.localStorage.removeItem(STORAGE_KEY)
  } catch {
    // Private mode, a full quota: the filter just is not remembered.
  }
}

/** How many conversations each scope holds: all of them, the chats, and
 *  each project (with its worktrees'). */
export interface ConversationsScopeCounts {
  all: number
  chat: number
  byFolder: ReadonlyMap<number, number>
}

export function countConversationsScopes(
  sections: ConversationsSections,
  allFolders: readonly FolderDetail[]
): ConversationsScopeCounts {
  const folders = new Map(allFolders.map((f) => [f.id, f]))
  const byFolder = new Map<number, number>()
  let all = 0
  let chat = 0
  for (const list of [
    sections.pinned,
    sections.needs,
    sections.running,
    sections.unread,
    sections.recent,
  ]) {
    for (const row of list) {
      all += 1
      if (row.isChat) {
        chat += 1
        continue
      }
      const root = rootFolderId(row.folderId, folders)
      byFolder.set(root, (byFolder.get(root) ?? 0) + 1)
    }
  }
  return { all, chat, byFolder }
}
