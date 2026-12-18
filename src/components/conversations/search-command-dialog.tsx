"use client"

import { useState, useEffect, useRef, useCallback, useMemo } from "react"
import { formatDistanceToNow } from "date-fns"
import { enUS, zhCN, zhTW } from "date-fns/locale"
import { File, Folder, Loader2, MessageSquare } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useConversationSearchJumpStore } from "@/stores/conversation-search-jump-store"
import { useTabActions } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useWorkspaceActions } from "@/contexts/workspace-context"
import { searchConversations } from "@/lib/api"
import type {
  AgentType,
  ConversationSearchHit,
  ConversationSearchIndexStatus,
  ConversationSearchScopeKind,
  ConversationSearchSnippet,
  ConversationStatus,
} from "@/lib/types"
import { useFileTree, type FlatFileEntry } from "@/hooks/use-file-tree"
import { rankFileMatches } from "@/lib/file-search-match"
import { splitMarkedSnippet } from "@/lib/conversation-search-snippet"
import { compareAgentType } from "@/lib/types"
import { getAgentLabel } from "@/lib/custom-agents"
import { AgentIcon } from "@/components/agent-icon"
import { ConversationStatusDot } from "@/components/conversations/conversation-status-dot"
import {
  CommandDialog,
  CommandInput,
  CommandList,
  CommandEmpty,
  CommandGroup,
  CommandItem,
} from "@/components/ui/command"
import { cn } from "@/lib/utils"
import { formatConversationTitle } from "@/lib/conversation-title"

type SearchTab = "conversations" | "files"
type ScopeValue = "all" | "chat" | `folder:${number}`

interface SearchCommandDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
}

function parseScopeValue(value: ScopeValue): {
  scope: ConversationSearchScopeKind
  folderId: number | null
} {
  if (value === "all") return { scope: "all", folderId: null }
  if (value === "chat") return { scope: "chat", folderId: null }
  const id = Number(value.slice("folder:".length))
  return Number.isFinite(id) && id > 0
    ? { scope: "folder", folderId: id }
    : { scope: "all", folderId: null }
}

export function SearchCommandDialog({
  open,
  onOpenChange,
}: SearchCommandDialogProps) {
  const t = useTranslations("Folder.search")
  const locale = useLocale()
  const dateFnsLocale =
    locale === "zh-CN" ? zhCN : locale === "zh-TW" ? zhTW : enUS
  const { activeFolder: folder, activeFolderId } = useActiveFolder()
  const allConversations = useAppWorkspaceStore((s) => s.conversations ?? [])
  const rawFolders = useAppWorkspaceStore(
    (s) => s.allFolders ?? s.folders ?? []
  )
  const requestJump = useConversationSearchJumpStore((s) => s.requestJump)
  const { openTab } = useTabActions()
  const { openConversations } = useWorkbenchRoute()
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
  const [scopeValue, setScopeValue] = useState<ScopeValue>("all")
  const [agentFilter, setAgentFilter] = useState<AgentType | null>(null)
  const [results, setResults] = useState<ConversationSearchHit[]>([])
  const [indexStatus, setIndexStatus] =
    useState<ConversationSearchIndexStatus | null>(null)
  const [searching, setSearching] = useState(false)
  const debounceRef = useRef<ReturnType<typeof setTimeout>>(undefined)
  const requestSeqRef = useRef(0)

  const folderPath = folder?.path ?? ""

  // Regular project folders for the Search Scope selector, with the active
  // project folder pinned first so narrowing back to it is one click.
  const projectFolders = useMemo(() => {
    const regular = rawFolders.filter(
      (f) => f.kind == null || f.kind === "regular"
    )
    if (activeFolderId == null) return regular
    return [...regular].sort((a, b) => {
      if (a.id === activeFolderId) return -1
      if (b.id === activeFolderId) return 1
      return 0
    })
  }, [rawFolders, activeFolderId])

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

  // Compute which agent types exist in the selected Search Scope
  const availableAgents = useMemo(() => {
    const { scope, folderId } = parseScopeValue(scopeValue)
    const inScope = allConversations.filter((c) => {
      if (scope === "chat") return c.kind === "chat"
      if (scope === "folder" && folderId != null) {
        return c.folder_id === folderId && c.kind !== "chat"
      }
      return true
    })
    return Array.from(new Set(inScope.map((c) => c.agent_type))).sort(
      compareAgentType
    )
  }, [allConversations, scopeValue])

  // The backend ranks the whole workspace before capping the response, so a
  // deeply nested match remains reachable without retaining the full index.
  const filteredFiles = useMemo(
    () => rankFileMatches(query, allFiles, 100),
    [allFiles, query]
  )

  const doSearch = useCallback(
    async (q: string, scopeVal: ScopeValue, agent: AgentType | null) => {
      if (!q.trim() && !agent) {
        requestSeqRef.current += 1
        setResults([])
        setIndexStatus(null)
        setSearching(false)
        return
      }
      const seq = ++requestSeqRef.current
      const { scope, folderId } = parseScopeValue(scopeVal)
      setSearching(true)
      try {
        const res = await searchConversations({
          query: q.trim(),
          scope,
          folder_id: folderId,
          agent_type: agent,
          limit: 40,
        })
        if (seq !== requestSeqRef.current) return
        setResults(res.hits)
        setIndexStatus(res.index_status)
      } catch {
        if (seq !== requestSeqRef.current) return
        setResults([])
      } finally {
        if (seq === requestSeqRef.current) {
          setSearching(false)
        }
      }
    },
    []
  )

  // Debounced search on query/scope/agent change (conversations tab only)
  useEffect(() => {
    if (!open || activeTab !== "conversations") return
    if (debounceRef.current) clearTimeout(debounceRef.current)
    debounceRef.current = setTimeout(() => {
      void doSearch(query, scopeValue, agentFilter)
    }, 250)
    return () => {
      if (debounceRef.current) clearTimeout(debounceRef.current)
    }
  }, [open, query, scopeValue, agentFilter, doSearch, activeTab])

  // Reset state when dialog closes. Kept in an effect because it also resets
  // the shared file-tree hook (`resetFileTree`), which is not this component's
  // own state and so cannot be adjusted during render.
  useEffect(() => {
    if (!open) {
      requestSeqRef.current += 1
      // eslint-disable-next-line react-hooks/set-state-in-effect -- reset on close alongside the file-tree hook reset
      setQuery("")
      setScopeValue("all")
      setAgentFilter(null)
      setResults([])
      setIndexStatus(null)
      setActiveTab("conversations")
      // Like the full re-list this replaced, each opening searches files as
      // they are now, not a native snapshot left over from before it opened.
      resetFileTree(true)
    }
  }, [open, resetFileTree])

  const handleSelectHit = useCallback(
    (hit: ConversationSearchHit, snippet?: ConversationSearchSnippet) => {
      const targetSnippet = snippet ?? hit.snippets[0]
      if (targetSnippet) {
        requestJump({
          conversationId: hit.conversation.id,
          turnIndex: targetSnippet.turn_index,
          turnId: targetSnippet.turn_id,
        })
      }
      // Leave any workbench route (e.g. Automations) so the picked conversation
      // isn't stranded behind the route overlay — covers re-selecting the
      // already-active tab, which doesn't change activeTabId.
      openConversations()
      openTab(
        hit.conversation.folder_id,
        hit.conversation.id,
        hit.conversation.agent_type,
        true
      )
      onOpenChange(false)
    },
    [openTab, onOpenChange, openConversations, requestJump]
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

  const showIndexingProgress =
    activeTab === "conversations" &&
    query.trim().length > 0 &&
    indexStatus != null &&
    (indexStatus.is_indexing ||
      indexStatus.indexed_conversations < indexStatus.total_conversations)

  return (
    <CommandDialog
      title={
        folder
          ? t("dialogTitleWithFolder", { name: folder.name })
          : t("dialogTitle")
      }
      open={open}
      onOpenChange={onOpenChange}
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
      {/* Tabs + Search Scope selector: h-11 (44px) centers at 22px, aligning with the top-1.5 (6px) icon-sm (32px) dialog close button; pe-14 clears its 48px footprint */}
      <div className="flex h-11 items-center justify-between gap-2 border-b ps-3 pe-14">
        <div className="flex items-center gap-0">
          <button
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => switchTab("conversations")}
            className={cn(
              "relative h-11 px-3 text-sm font-medium transition-colors",
              activeTab === "conversations"
                ? "text-foreground"
                : "text-muted-foreground hover:text-foreground"
            )}
          >
            {t("tabConversations")}
            {activeTab === "conversations" && (
              <span className="absolute bottom-0 left-3 right-3 h-0.5 bg-foreground rounded-full" />
            )}
          </button>
          <button
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => switchTab("files")}
            className={cn(
              "relative h-11 px-3 text-sm font-medium transition-colors",
              activeTab === "files"
                ? "text-foreground"
                : "text-muted-foreground hover:text-foreground"
            )}
          >
            {t("tabFiles")}
            {activeTab === "files" && (
              <span className="absolute bottom-0 left-3 right-3 h-0.5 bg-foreground rounded-full" />
            )}
          </button>
        </div>

        {activeTab === "conversations" && (
          <select
            aria-label={t("scopeLabel")}
            value={scopeValue}
            onChange={(e) => {
              setScopeValue(e.target.value as ScopeValue)
              inputRef.current?.focus()
            }}
            className="h-7 max-w-44 truncate rounded-md border border-border bg-background px-2 text-xs text-foreground outline-none focus:ring-1 focus:ring-ring"
          >
            <option value="all">{t("scopeAll")}</option>
            <option value="chat">{t("scopeChat")}</option>
            {projectFolders.map((f) => (
              <option key={f.id} value={`folder:${f.id}`}>
                {f.alias || f.name}
              </option>
            ))}
          </select>
        )}
      </div>

      <CommandInput
        ref={inputRef}
        placeholder={placeholder}
        value={query}
        onValueChange={setQuery}
      />

      {/* Agent filter (conversations tab only). */}
      {activeTab === "conversations" && availableAgents.length > 1 && (
        <div className="flex flex-wrap items-center gap-1 px-3 py-2 border-b">
          <button
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => setAgentFilter(null)}
            className={cn(
              "h-6 shrink-0 text-xs px-2 rounded-md transition-colors",
              agentFilter === null
                ? "bg-secondary text-secondary-foreground"
                : "text-muted-foreground hover:text-foreground"
            )}
          >
            {t("allAgents")}
          </button>
          {availableAgents.map((at) => (
            <button
              key={at}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => setAgentFilter(at)}
              className={cn(
                "flex shrink-0 items-center gap-1.5 h-6 text-xs px-2 rounded-md transition-colors",
                agentFilter === at
                  ? "bg-secondary text-secondary-foreground"
                  : "text-muted-foreground hover:text-foreground"
              )}
            >
              <AgentIcon agentType={at} className="w-3.5 h-3.5" />
              {getAgentLabel(at)}
            </button>
          ))}
        </div>
      )}

      <CommandList className="min-h-96">
        {/* Conversations tab */}
        {activeTab === "conversations" && (
          <>
            <CommandEmpty>
              {searching
                ? t("searching")
                : !query.trim() && !agentFilter
                  ? t("typeToSearch")
                  : t("noResults")}
            </CommandEmpty>
            {results.length > 0 && (
              <CommandGroup>
                {results.map((hit) => {
                  const conv = hit.conversation
                  const titleText =
                    formatConversationTitle(conv.title) ||
                    t("untitledConversation")
                  return (
                    <div
                      key={conv.id}
                      className="mb-1.5 rounded-md border border-border/60 last:mb-0"
                    >
                      <CommandItem
                        value={`conv-${conv.id}`}
                        onSelect={() => handleSelectHit(hit)}
                        className="flex items-center gap-2"
                      >
                        <ConversationStatusDot
                          status={conv.status as ConversationStatus}
                        />
                        <span className="flex-1 truncate font-medium">
                          {titleText}
                        </span>
                        {conv.kind === "chat" ? (
                          <span className="inline-flex items-center gap-1 rounded bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground shrink-0">
                            <MessageSquare className="h-2.5 w-2.5" />
                            {t("scopeChat")}
                          </span>
                        ) : hit.folder_name ? (
                          <span className="inline-flex items-center gap-1 rounded bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground shrink-0 max-w-28 truncate">
                            <Folder className="h-2.5 w-2.5 shrink-0" />
                            <span className="truncate">{hit.folder_name}</span>
                          </span>
                        ) : null}
                        <span className="text-xs text-muted-foreground shrink-0">
                          {getAgentLabel(conv.agent_type)}
                        </span>
                        <span className="text-xs text-muted-foreground shrink-0">
                          {formatDistanceToNow(new Date(conv.updated_at), {
                            addSuffix: true,
                            locale: dateFnsLocale,
                          })}
                        </span>
                      </CommandItem>

                      {hit.snippets.length > 0 && (
                        <div className="border-t border-border/40 divide-y divide-border/30">
                          {hit.snippets.map((snippet) => {
                            const segments = splitMarkedSnippet(snippet.snippet)
                            return (
                              <CommandItem
                                key={`${conv.id}-${snippet.turn_index}-${snippet.turn_id}`}
                                value={`conv-${conv.id}-turn-${snippet.turn_index}`}
                                onSelect={() => handleSelectHit(hit, snippet)}
                                className="flex items-start gap-2 py-1.5 pl-7 pr-2 text-xs text-muted-foreground"
                              >
                                <span
                                  className={cn(
                                    "mt-0.5 shrink-0 rounded px-1 py-0.5 text-[10px] font-medium leading-none",
                                    snippet.role === "user"
                                      ? "bg-blue-500/10 text-blue-600 dark:text-blue-400"
                                      : "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                                  )}
                                >
                                  {snippet.role === "user"
                                    ? t("roleUser")
                                    : t("roleAssistant")}
                                </span>
                                <span className="line-clamp-2 flex-1 break-words leading-relaxed">
                                  {segments.map((seg, i) =>
                                    seg.marked ? (
                                      <mark
                                        key={i}
                                        className="rounded-sm bg-amber-200/80 px-0.5 text-foreground dark:bg-amber-500/35"
                                      >
                                        {seg.text}
                                      </mark>
                                    ) : (
                                      <span key={i}>{seg.text}</span>
                                    )
                                  )}
                                </span>
                              </CommandItem>
                            )
                          })}
                        </div>
                      )}
                    </div>
                  )
                })}
              </CommandGroup>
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

      {showIndexingProgress && indexStatus && (
        <div className="flex items-center gap-2 border-t bg-muted/40 px-3 py-1.5 text-xs text-muted-foreground">
          <Loader2 className="h-3 w-3 animate-spin shrink-0" />
          <span>
            {t("indexingProgress", {
              indexed: indexStatus.indexed_conversations,
              total: indexStatus.total_conversations,
            })}
          </span>
        </div>
      )}
    </CommandDialog>
  )
}
