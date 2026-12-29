"use client"

import {
  useState,
  useEffect,
  useRef,
  useCallback,
  useMemo,
  type ReactNode,
} from "react"
import { File, Folder } from "lucide-react"
import { useTranslations } from "next-intl"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useWorkspaceActions } from "@/contexts/workspace-context"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import { useFileTree, type FlatFileEntry } from "@/hooks/use-file-tree"
import { rankFileMatches } from "@/lib/file-search-match"
import {
  excludeChatFolders,
  formatFolderLabelWithAlias,
} from "@/lib/folder-display"
import { compareAgentType, type AgentType } from "@/lib/types"
import { getAgentLabel } from "@/lib/custom-agents"
import { AgentIcon } from "@/components/agent-icon"
import { SearchHitRow } from "@/components/conversations/search/search-hit-row"
import { useConversationSearch } from "@/components/conversations/search/use-conversation-search"
import { useOpenSearchHit } from "@/components/conversations/search/use-open-search-hit"
import {
  CommandDialog,
  CommandInput,
  CommandList,
  CommandEmpty,
  CommandGroup,
  CommandItem,
} from "@/components/ui/command"
import { cn } from "@/lib/utils"

type SearchTab = "conversations" | "files"

/** The folders whose conversations are searched. */
type SearchScope = "all" | "folder"

interface SearchCommandDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** One of a row of filters. Leaves the cursor in the search box. */
function FilterChip({
  selected,
  onSelect,
  className,
  children,
}: {
  selected: boolean
  onSelect: () => void
  className?: string
  children: ReactNode
}) {
  return (
    <button
      type="button"
      aria-pressed={selected}
      onMouseDown={(e) => e.preventDefault()}
      onClick={onSelect}
      className={cn(
        "flex h-6 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs transition-colors",
        selected
          ? "bg-secondary text-secondary-foreground"
          : "text-muted-foreground hover:text-foreground",
        className
      )}
    >
      {children}
    </button>
  )
}

export function SearchCommandDialog({
  open,
  onOpenChange,
}: SearchCommandDialogProps) {
  const t = useTranslations("Folder.search")
  const tList = useTranslations("ConversationSearch.list")
  const { activeFolder: folder } = useActiveFolder()
  const allConversations = useAppWorkspaceStore((s) => s.conversations)
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const folderNames = useMemo(
    () =>
      new Map(
        excludeChatFolders(allFolders).map((f) => [
          f.id,
          formatFolderLabelWithAlias(f),
        ])
      ),
    [allFolders]
  )
  const openHit = useOpenSearchHit()
  const { openFilePreview } = useWorkspaceActions()
  const { revealInFileTree } = useAuxPanelContext()

  const [activeTab, setActiveTab] = useState<SearchTab>("conversations")
  // The search box owns the keyboard: the dialog opens with the cursor in it,
  // and switching tabs or agent filters leaves it there, so typing always
  // searches.
  const inputRef = useRef<HTMLInputElement>(null)
  const switchTab = useCallback((tab: SearchTab) => {
    setActiveTab(tab)
    inputRef.current?.focus()
  }, [])
  const [query, setQuery] = useState("")
  // The search box's text as an IME composition began, while one goes on: the
  // letters typed on the way to a Chinese or Japanese word are not a query.
  const [beforeComposing, setBeforeComposing] = useState<string | null>(null)
  const words = beforeComposing ?? query
  const [scope, setScope] = useState<SearchScope>("all")
  const [agentFilter, setAgentFilter] = useState<AgentType | null>(null)

  // A conversation without a folder has a hidden one of its own, which is no
  // place to search in.
  const scopeFolder = folder?.kind === "regular" ? folder : null
  const scopeFolderId =
    scope === "folder" && scopeFolder ? scopeFolder.id : null

  // The agents that have conversations in the scope.
  const availableAgents = useMemo(() => {
    const agents = new Set<AgentType>()
    for (const c of allConversations) {
      if (scopeFolderId === null || c.folder_id === scopeFolderId) {
        agents.add(c.agent_type)
      }
    }
    return Array.from(agents).sort(compareAgentType)
  }, [allConversations, scopeFolderId])
  const offersAgents = availableAgents.length > 1
  // One that the scope no longer offers would filter without being seen.
  const agentType =
    offersAgents && agentFilter && availableAgents.includes(agentFilter)
      ? agentFilter
      : null

  const { hits, more, status, searching, failed } = useConversationSearch({
    query: words,
    folderIds: scopeFolderId === null ? null : [scopeFolderId],
    agentType,
    enabled: open && activeTab === "conversations" && beforeComposing === null,
  })

  const folderPath = folder?.path ?? ""

  // File search via shared hook (lazy-loaded when files tab is active)
  const {
    allFiles,
    loading: filesLoading,
    reset: resetFileTree,
  } = useFileTree({
    folderPath: folderPath || undefined,
    enabled: open && activeTab === "files",
    query,
  })

  // The backend ranks the whole workspace before capping the response, so a
  // deeply nested match remains reachable without retaining the full index.
  const filteredFiles = useMemo(
    () => rankFileMatches(query, allFiles, 100),
    [allFiles, query]
  )

  // Reset state when dialog closes. Kept in an effect because it also resets
  // the shared file-tree hook (`resetFileTree`), which is not this component's
  // own state and so cannot be adjusted during render.
  useEffect(() => {
    if (!open) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- reset on close alongside the file-tree hook reset
      setQuery("")
      setBeforeComposing(null)
      setScope("all")
      setAgentFilter(null)
      setActiveTab("conversations")
      // Like the full re-list this replaced, each opening searches files as
      // they are now, not a native snapshot left over from before it opened.
      resetFileTree(true)
    }
  }, [open, resetFileTree])

  const handleSelectHit = useCallback(
    (hit: ConversationSearchHit) => {
      openHit(hit)
      onOpenChange(false)
    },
    [openHit, onOpenChange]
  )

  const handleSelectFile = useCallback(
    (entry: FlatFileEntry) => {
      if (entry.kind === "dir") {
        revealInFileTree(entry.relativePath)
      } else {
        // Reveal parent directory in file tree, then open the file
        const lastSlash = entry.relativePath.lastIndexOf("/")
        if (lastSlash > 0) {
          revealInFileTree(entry.relativePath.slice(0, lastSlash))
        }
        openFilePreview(entry.relativePath)
      }
      onOpenChange(false)
    },
    [revealInFileTree, openFilePreview, onOpenChange]
  )

  const placeholder =
    activeTab === "conversations" ? t("placeholder") : t("filePlaceholder")
  // Files are always the current folder's.
  const inFolder = activeTab === "files" || scopeFolderId !== null

  return (
    <CommandDialog
      title={
        folder && inFolder
          ? t("dialogTitleWithFolder", { name: folder.name })
          : t("dialogTitle")
      }
      open={open}
      onOpenChange={onOpenChange}
      // What both tabs list was matched already, and a conversation that has
      // the words in a message doesn't have them in its row's value.
      shouldFilter={false}
      // Not `autoFocus`: an input focused while mounting takes focus before
      // the focus trap starts listening, so the trap never records it and has
      // nothing to pull focus back to when the chat composer behind the dialog
      // refocuses itself at the end of a turn — the rest of the query would be
      // typed into the composer.
      onOpenAutoFocus={(event) => {
        event.preventDefault()
        inputRef.current?.focus()
      }}
    >
      {/* Which folders' conversations are searched. `pr-12` clears the close
          button, which is on the right in either direction. */}
      {activeTab === "conversations" && scopeFolder && (
        <div
          role="group"
          aria-label={tList("scope")}
          className="flex items-center gap-1 border-b py-2 pr-12 pl-3"
        >
          <FilterChip
            selected={scopeFolderId === null}
            onSelect={() => setScope("all")}
          >
            {tList("allFolders")}
          </FilterChip>
          <FilterChip
            selected={scopeFolderId !== null}
            onSelect={() => setScope("folder")}
            className="min-w-0 shrink"
          >
            <Folder className="size-3.5 shrink-0" />
            <span className="truncate" dir="auto">
              {formatFolderLabelWithAlias(scopeFolder)}
            </span>
          </FilterChip>
        </div>
      )}

      {/* Folder context header */}
      {activeTab === "files" && folder && (
        <div className="flex items-center gap-2 border-b px-4 py-2.5">
          <Folder className="w-4 h-4 shrink-0 text-muted-foreground" />
          <span className="text-sm font-medium truncate">
            {t("dialogTitleWithFolder", { name: folder.name })}
          </span>
        </div>
      )}

      {/* Tabs */}
      <div className="flex items-center gap-0 border-b px-3">
        <button
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => switchTab("conversations")}
          className={cn(
            "relative h-9 px-3 text-sm font-medium transition-colors",
            activeTab === "conversations"
              ? "text-foreground"
              : "text-muted-foreground hover:text-foreground"
          )}
        >
          {t("tabConversations")}
          {activeTab === "conversations" && (
            <span className="absolute bottom-0 left-3 right-3 h-0.5 bg-foreground rounded-4xl" />
          )}
        </button>
        <button
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => switchTab("files")}
          className={cn(
            "relative h-9 px-3 text-sm font-medium transition-colors",
            activeTab === "files"
              ? "text-foreground"
              : "text-muted-foreground hover:text-foreground"
          )}
        >
          {t("tabFiles")}
          {activeTab === "files" && (
            <span className="absolute bottom-0 left-3 right-3 h-0.5 bg-foreground rounded-4xl" />
          )}
        </button>
      </div>

      <CommandInput
        ref={inputRef}
        placeholder={placeholder}
        value={query}
        onValueChange={setQuery}
        onKeyDown={(event) => {
          // The rows are still those of the words before: Enter is not for
          // them.
          if (event.key === "Enter" && activeTab === "conversations") {
            if (searching) event.preventDefault()
          }
        }}
        onCompositionStart={(event) =>
          setBeforeComposing(event.currentTarget.value)
        }
        onCompositionEnd={(event) => {
          // The composed word is in the box now, whether or not this engine
          // follows up with a change event of its own.
          setQuery(event.currentTarget.value)
          setBeforeComposing(null)
        }}
      />

      {/* Agent filter (conversations tab only). Wraps: one chip per agent type
          present in the scope, each carrying a full name, so a workspace with
          a dozen enabled agents runs past the dialog — which is
          `overflow-hidden`, so the tail chips were clipped away and simply
          could not be clicked. Wrapping keeps every filter reachable and lets
          the block grow by a row instead of hiding options. */}
      {activeTab === "conversations" && offersAgents && (
        <div className="flex flex-wrap items-center gap-1 px-3 py-2 border-b">
          <FilterChip
            selected={agentType === null}
            onSelect={() => setAgentFilter(null)}
          >
            {t("allAgents")}
          </FilterChip>
          {availableAgents.map((at) => (
            <FilterChip
              key={at}
              selected={agentType === at}
              onSelect={() => setAgentFilter(at)}
            >
              <AgentIcon agentType={at} className="w-3.5 h-3.5" />
              {getAgentLabel(at)}
            </FilterChip>
          ))}
        </div>
      )}

      <CommandList className="min-h-96">
        {/* Conversations tab */}
        {activeTab === "conversations" && (
          <>
            <CommandEmpty>
              {!words.trim() && !agentType
                ? t("typeToSearch")
                : searching
                  ? t("searching")
                  : failed
                    ? tList("failed")
                    : t("noResults")}
            </CommandEmpty>
            {hits.length > 0 && (
              <CommandGroup>
                {hits.map((hit, index) => (
                  <CommandItem
                    key={hit.conversation.id}
                    // By its place: cmdk keeps the value it has selected, and
                    // a new list is to start at its first row, which Enter
                    // opens, wherever the conversation selected before went.
                    value={`hit-${index}`}
                    onSelect={() => handleSelectHit(hit)}
                  >
                    <SearchHitRow
                      hit={hit}
                      query={words}
                      folderName={
                        folderNames.get(hit.conversation.folder_id) ?? null
                      }
                    />
                  </CommandItem>
                ))}
              </CommandGroup>
            )}
            {more && (
              <p className="px-4 pt-1 pb-3 text-center text-xs text-muted-foreground">
                {tList("more")}
              </p>
            )}
          </>
        )}

        {/* Files tab */}
        {activeTab === "files" && (
          <>
            <CommandEmpty>
              {filesLoading
                ? t("searching")
                : !query.trim()
                  ? t("typeToSearchFiles")
                  : t("noResults")}
            </CommandEmpty>
            {filteredFiles.length > 0 && (
              <CommandGroup>
                {filteredFiles.map((entry) => (
                  <CommandItem
                    key={entry.relativePath}
                    value={entry.relativePath}
                    onSelect={() => handleSelectFile(entry)}
                  >
                    {entry.kind === "dir" ? (
                      <Folder className="w-4 h-4 shrink-0 text-blue-500" />
                    ) : (
                      <File className="w-4 h-4 shrink-0 text-muted-foreground" />
                    )}
                    <span className="flex-1 truncate">{entry.name}</span>
                    <span className="text-xs text-muted-foreground shrink-0 truncate max-w-48">
                      {entry.relativePath}
                    </span>
                  </CommandItem>
                ))}
              </CommandGroup>
            )}
          </>
        )}
      </CommandList>

      {/* What the list may be missing. */}
      {activeTab === "conversations" && status && !status.enabled ? (
        <p className="border-t px-4 py-2 text-xs text-muted-foreground">
          {tList("titlesOnly")}
        </p>
      ) : activeTab === "conversations" && status?.building ? (
        <p className="border-t px-4 py-2 text-xs text-muted-foreground tabular-nums">
          {tList("building", { done: status.done, total: status.total })}
        </p>
      ) : null}
    </CommandDialog>
  )
}
