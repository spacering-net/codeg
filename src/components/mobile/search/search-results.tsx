"use client"

import { useEffect, useRef, type ReactNode } from "react"
import { Loader2, Search } from "lucide-react"
import { useTranslations } from "next-intl"

import { SearchHitRow } from "@/components/conversations/search/search-hit-row"
import { useConversationSearch } from "@/components/conversations/search/use-conversation-search"
import { Button } from "@/components/ui/button"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import type { AgentType, FolderDetail } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

import { useMobileLayout } from "../mobile-layout"
import { MOBILE_GUTTER } from "../mobile-metrics"
import { useMobileLocationSelect } from "../mobile-navigator"

/** The project a folder is of, by the name the person gave it: a worktree
 *  goes by its repository's, as in the list of conversations. */
function projectNameOf(
  folderId: number,
  allFolders: readonly FolderDetail[]
): string | null {
  const folder = allFolders.find((f) => f.id === folderId)
  if (!folder) return null
  const root =
    folder.parent_id != null
      ? (allFolders.find((f) => f.id === folder.parent_id) ?? folder)
      : folder
  return root.alias?.trim() || root.name
}

/** What stands where the results would. */
function Blank({ children }: { children: ReactNode }) {
  return (
    <div
      role="status"
      className="flex flex-col items-center gap-3 px-10 py-16 text-center text-sm text-muted-foreground"
    >
      {children}
    </div>
  )
}

/**
 * The search's results, and what there is to say in their place or under
 * them. The answer to the last words stays while the next is on its way,
 * dimmed once that takes a while.
 */
export function SearchResults({
  query,
  folderIds,
  agentType,
  onOpen,
  onRetry,
  onClearFilter,
}: {
  query: string
  /** `null`: every folder's conversations. */
  folderIds: number[] | null
  agentType: AgentType | null
  onOpen: (hit: ConversationSearchHit) => void
  onRetry: () => void
  onClearFilter: () => void
}) {
  const t = useTranslations("ConversationSearch.phone")
  const tMobile = useTranslations("Mobile")
  // On screen or under a conversation it opened alike: what it found has to
  // be there on the way back.
  const { hits, more, status, searching, failed } = useConversationSearch({
    query,
    folderIds,
    agentType,
    enabled: true,
  })
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  // The conversation open beside the search (a wide screen), marked in it.
  const compact = useMobileLayout() === "compact"
  const openId = useMobileLocationSelect(({ view }) =>
    !compact && view?.v === "conv" ? view.id : null
  )

  // Another search is read from its first result. By what the search is, not
  // its objects: the folders being fetched again is not another search.
  const scroller = useRef<HTMLDivElement>(null)
  const folderKey = folderIds?.join() ?? ""
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0
  }, [query, folderKey, agentType])

  // An agent chosen without words lists its conversations.
  const asked = query.trim() !== ""
  const idle = !asked && agentType === null
  const filtered = folderIds !== null || agentType !== null
  const notes: string[] = []
  if (!idle && !failed) {
    if (more) notes.push(t("more"))
    if (status?.building) {
      notes.push(t("building", { done: status.done, total: status.total }))
    }
    // An answer without a status: from a server that has no search over what
    // conversations say.
    if (asked && (status ? !status.enabled : !searching)) {
      notes.push(t("titlesOnly"))
    }
  }

  let body: ReactNode
  if (idle) {
    body = (
      <Blank>
        <Search className="size-8 opacity-40" aria-hidden />
        <p>{t("hint")}</p>
      </Blank>
    )
  } else if (failed) {
    body = (
      <Blank>
        <p>{t("failed")}</p>
        <Button size="sm" variant="secondary" onClick={onRetry}>
          {tMobile("conversations.retry")}
        </Button>
      </Blank>
    )
  } else if (hits.length > 0) {
    body = (
      <ul
        aria-label={t("results")}
        aria-busy={searching}
        className={cn(
          "transition-opacity",
          searching && "opacity-60 delay-300"
        )}
      >
        {hits.map((hit) => {
          const { id, folder_id, kind } = hit.conversation
          const selected = id === openId
          return (
            <li key={id}>
              <button
                type="button"
                aria-current={selected ? "page" : undefined}
                onClick={() => onOpen(hit)}
                className={cn(
                  "flex min-h-12 w-full items-center py-2.5 text-start text-[0.9375rem] active:bg-muted/70",
                  MOBILE_GUTTER,
                  selected ? "bg-muted" : "hover:bg-muted/50"
                )}
              >
                <SearchHitRow
                  hit={hit}
                  query={query}
                  folderName={
                    kind === "chat"
                      ? tMobile("conversation.chat")
                      : projectNameOf(folder_id, allFolders)
                  }
                />
              </button>
            </li>
          )
        })}
      </ul>
    )
  } else if (searching) {
    body = (
      <Blank>
        <Loader2 className="size-6 animate-spin opacity-60" aria-hidden />
        <p>{t("searching")}</p>
      </Blank>
    )
  } else {
    body = (
      <Blank>
        <p>{t("none")}</p>
        {filtered ? (
          <Button size="sm" variant="secondary" onClick={onClearFilter}>
            {t("searchAll")}
          </Button>
        ) : null}
      </Blank>
    )
  }

  return (
    <div
      ref={scroller}
      className="min-h-0 flex-1 overflow-y-auto overscroll-contain pb-[calc(1rem+var(--connection-notice-room,0px))]"
    >
      {body}
      {notes.length > 0 ? (
        <div
          className={cn(
            "flex flex-col gap-1 py-3 text-center text-xs text-muted-foreground",
            MOBILE_GUTTER
          )}
        >
          {notes.map((note) => (
            <p key={note}>{note}</p>
          ))}
        </div>
      ) : null}
    </div>
  )
}
