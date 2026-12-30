"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { ArrowLeft, ListFilter, Search, X } from "lucide-react"
import { useTranslations } from "next-intl"
import { useShallow } from "zustand/react/shallow"

import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import { isImeCompositionKey } from "@/lib/ime-composition"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useConversationJumpStore } from "@/stores/conversation-jump-store"

import {
  MOBILE_BACK_ICON,
  MOBILE_HEADER_ROW,
  MOBILE_ICON,
  MOBILE_ICON_BUTTON,
} from "../mobile-metrics"
import { useMobileNavActions } from "../mobile-navigator"
import {
  EMPTY_SEARCH_FILTER,
  SearchFilterSheet,
  type SearchFilter,
} from "./search-filter-sheet"
import { SearchResults } from "./search-results"

/** How long a word still being composed rests before it is searched for. */
const COMPOSING_REST_MS = 700

/**
 * What the box holds, and what of it is searched for. The letters typed on
 * the way to a Chinese or Japanese word are not, while they keep coming; but
 * Android's keyboards compose every word, whatever the language, and end it
 * only at the next space — so one that rests is.
 */
function useSearchWords() {
  const [text, setText] = useState("")
  const [query, setQuery] = useState("")
  const composing = useRef(false)
  const rest = useRef<number | null>(null)
  const cancelRest = useCallback(() => {
    if (rest.current === null) return
    window.clearTimeout(rest.current)
    rest.current = null
  }, [])
  useEffect(() => cancelRest, [cancelRest])

  const change = useCallback(
    (value: string) => {
      cancelRest()
      setText(value)
      if (!composing.current) {
        setQuery(value)
        return
      }
      rest.current = window.setTimeout(() => {
        rest.current = null
        setQuery(value)
      }, COMPOSING_REST_MS)
    },
    [cancelRest]
  )
  const startComposing = useCallback(() => {
    composing.current = true
  }, [])
  /** With what the box holds then: not every engine follows up with a
   *  change of its own. */
  const endComposing = useCallback(
    (value: string) => {
      composing.current = false
      change(value)
    },
    [change]
  )
  return { text, query, change, startComposing, endComposing }
}

/**
 * The search over the conversations, in the place of their list: its box on
 * top, with ← back to the list and the filter, and the results under it. A
 * result opens its conversation at the message that has the words, over the
 * search on a phone and beside it on a wide screen. The shell keeps it
 * mounted under what it opened.
 */
export function MobileSearchScreen() {
  const t = useTranslations("ConversationSearch.phone")
  const tMobile = useTranslations("Mobile")
  const { push, closeSearch } = useMobileNavActions()
  const requestJump = useConversationJumpStore((s) => s.request)
  const inputRef = useRef<HTMLInputElement>(null)
  const { text, query, change, startComposing, endComposing } = useSearchWords()
  const [filter, setFilter] = useState<SearchFilter>(EMPTY_SEARCH_FILTER)
  const [filterOpen, setFilterOpen] = useState(false)
  // Trying again after a failure is another search, from the start.
  const [attempt, setAttempt] = useState(0)

  // A project is its worktrees' folders too. One that is gone is no filter:
  // an empty list would say the same to the server as none.
  const folderIds = useAppWorkspaceStore(
    useShallow((s) => {
      if (filter.folderId === null) return null
      const ids = s.allFolders
        .filter(
          (f) => f.id === filter.folderId || f.parent_id === filter.folderId
        )
        .map((f) => f.id)
      return ids.length > 0 ? ids : null
    })
  )
  const filtered = folderIds !== null || filter.agentType !== null

  const open = useCallback(
    ({ conversation, best }: ConversationSearchHit) => {
      // The keyboard goes with the search: beside a wide screen's
      // conversation the box is still there, and would keep it up.
      inputRef.current?.blur()
      // Before it opens, so the view finds it as it mounts.
      if (best) requestJump(conversation.id, { matchId: best.match_id })
      push({ v: "conv", id: conversation.id })
    },
    [push, requestJump]
  )

  return (
    <>
      <header
        className={cn(
          "flex shrink-0 items-center gap-1 border-b border-border/60",
          MOBILE_HEADER_ROW
        )}
      >
        <h1 className="sr-only">{t("title")}</h1>
        <button
          type="button"
          onClick={closeSearch}
          aria-label={tMobile("back")}
          className={MOBILE_ICON_BUTTON}
        >
          <ArrowLeft className={MOBILE_BACK_ICON} aria-hidden />
        </button>
        <div
          data-decor-part="field"
          className="flex h-10 min-w-0 flex-1 items-center gap-2 rounded-4xl bg-muted ps-3"
        >
          <Search
            aria-hidden
            className="size-4 shrink-0 text-muted-foreground"
          />
          <input
            ref={inputRef}
            type="text"
            inputMode="search"
            enterKeyHint="search"
            // As it mounts: within the tap that opened the search
            // (`ConversationsScreen`), which iOS wants for its keyboard.
            autoFocus
            autoComplete="off"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            value={text}
            placeholder={t("placeholder")}
            aria-label={t("title")}
            onChange={(event) => change(event.target.value)}
            onCompositionStart={startComposing}
            onCompositionEnd={(event) =>
              endComposing(event.currentTarget.value)
            }
            onKeyDown={(event) => {
              // It searches as it is typed: the keyboard's "search" only
              // puts the keyboard away, off the results.
              if (event.key === "Enter" && !isImeCompositionKey(event)) {
                event.currentTarget.blur()
              }
            }}
            className="h-full min-w-0 flex-1 bg-transparent text-base outline-none placeholder:text-muted-foreground"
          />
          {text !== "" ? (
            <button
              type="button"
              aria-label={t("clear")}
              onClick={() => {
                // Whatever was being composed goes too.
                endComposing("")
                inputRef.current?.focus()
              }}
              className="flex size-10 shrink-0 items-center justify-center rounded-4xl text-muted-foreground active:text-foreground"
            >
              <X className="size-4" aria-hidden />
            </button>
          ) : null}
        </div>
        <button
          type="button"
          aria-label={tMobile("filter.title")}
          onClick={() => {
            // Closed, the sheet would give the box its focus back, and the
            // keyboard with it.
            inputRef.current?.blur()
            setFilterOpen(true)
          }}
          className={MOBILE_ICON_BUTTON}
        >
          <ListFilter className={MOBILE_ICON} aria-hidden />
          {filtered ? (
            <span
              aria-hidden
              className="absolute end-2.5 top-2.5 size-[0.4375rem] rounded-full bg-primary"
            />
          ) : null}
        </button>
      </header>
      <SearchResults
        key={attempt}
        query={query}
        folderIds={folderIds}
        agentType={filter.agentType}
        onOpen={open}
        onRetry={() => setAttempt((n) => n + 1)}
        onClearFilter={() => setFilter(EMPTY_SEARCH_FILTER)}
      />
      <SearchFilterSheet
        open={filterOpen}
        onOpenChange={setFilterOpen}
        filter={folderIds === null ? { ...filter, folderId: null } : filter}
        onChange={setFilter}
      />
    </>
  )
}
