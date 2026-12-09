"use client"

/**
 * Extension attachment sources in the composer's "+" menu (plan §8.5
 * `attachmentSources`, phase two): a searchable source (debounced
 * `attachmentSearch`), a result list, and on choosing an item its text
 * snapshot (`attachmentResolve`) attached to the prompt.
 *
 * Owner after K2: B1. K2 passes `<ExtensionAttachmentSourceItems>` to
 * `ComposerAddMenu` as its `extensionItems` from `message-input.tsx`; B1
 * wires `onAttach` into the composer's attachments.
 *
 * Each source is a submenu: a search box on top (typing is debounced; an
 * answer for an older query, or for a context the input has left, is
 * dropped), the items below. Choosing an item closes the menu; its
 * snapshot is attached when the extension answers (through the `onAttach`
 * the item was chosen with, so the host can tell whether its input moved
 * on meanwhile), or the extension's error is shown and nothing is attached.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Puzzle, Search } from "lucide-react"
import { toast } from "sonner"

import {
  DropdownMenuItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
} from "@/components/ui/dropdown-menu"
import { ExtensionIcon } from "@/components/extensions/extension-icon"
import { extensionCommandErrorMessage } from "@/components/extensions/run-command"
import {
  useEnabledExtensions,
  useExtensionName,
} from "@/components/extensions/use-extension-ui"
import {
  mountsOf,
  useMountContext,
  type CaptureMountContext,
  type MountContext,
} from "@/components/extensions/mounts/slash-commands"
import { contribRequest } from "@/lib/extensions/api"
import { unwrapCallOutcome } from "@/lib/extensions/errors"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  AttachmentItem,
  AttachmentResolveInput,
  AttachmentResolveResult,
  AttachmentSearchInput,
  AttachmentSearchResult,
  AttachmentSourceContribution,
  ExtensionContributions,
} from "@/lib/extensions/types.gen"
import { isImeCompositionKey } from "@/lib/ime-composition"
import { useExtensionsStore } from "@/stores/extensions-store"

/** How long typing in a source's search box settles before it asks. */
export const ATTACHMENT_SEARCH_DEBOUNCE_MS = 250
/** The most sources one extension may declare (the contract's
 *  `MAX_ATTACHMENT_SOURCES`). */
export const MAX_EXTENSION_ATTACHMENT_SOURCES = 4
/** The most items one answer may list (the contract's
 *  `MAX_ATTACHMENT_RESULTS`). */
const MAX_RESULTS = 50

/** The submenu geometry of the "+" menu's lists. */
const SUBMENU_STYLE = {
  maxWidth: "min(20rem, calc(100vw - 1rem))",
  maxHeight: "min(32rem, var(--radix-dropdown-menu-content-available-height))",
} as const

export interface ExtensionAttachmentSourceItemsProps {
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** Attaches a resolved item's text snapshot. */
  onAttach?: (attachment: AttachmentResolveResult) => void
  /** The host's context check (same tab, same workspace, still mounted),
   *  captured when an item is chosen: a snapshot, or its error, arriving
   *  after the host moved on is dropped. The menu itself closes on
   *  choosing, so this is the host's to say. */
  captureContext?: CaptureMountContext
}

/** The menu items of the extensions' attachment sources. */
export function ExtensionAttachmentSourceItems({
  conversationId,
  folderPath,
  onAttach,
  captureContext,
}: ExtensionAttachmentSourceItemsProps) {
  const extensions = useEnabledExtensions()
  const context = useMountContext(conversationId, folderPath)
  const sources = useMemo(() => {
    if (!extensions) return []
    const list: Array<{
      key: string
      extension: ExtensionContributions
      source: AttachmentSourceContribution
    }> = []
    for (const extension of extensions.values()) {
      const declared = mountsOf(extension)?.attachmentSources ?? []
      for (const source of declared.slice(
        0,
        MAX_EXTENSION_ATTACHMENT_SOURCES
      )) {
        list.push({
          key: `${extension.instance}/${source.id}`,
          extension,
          source,
        })
      }
    }
    return list
  }, [extensions])
  if (sources.length === 0) return null
  return (
    <>
      {sources.map(({ key, extension, source }) => (
        <AttachmentSourceMenu
          key={key}
          sourceKey={key}
          extension={extension}
          source={source}
          context={context}
          onAttach={onAttach}
          captureContext={captureContext}
        />
      ))}
    </>
  )
}

/** A search's state; `key` names the query, context and activation its
 *  items answer (`searchKey`): items are shown and chosen only while it is
 *  the current one. */
type SearchState =
  | { status: "idle" | "loading"; key: string; items: AttachmentItem[] }
  | { status: "ready"; key: string; items: AttachmentItem[] }
  | { status: "error"; key: string; items: AttachmentItem[]; message: string }

const IDLE_SEARCH: SearchState = { status: "idle", key: "", items: [] }

function searchKey(
  query: string,
  context: MountContext,
  activation: string
): string {
  return JSON.stringify([
    query,
    context.conversationId ?? null,
    context.folderId ?? null,
    activation,
  ])
}

function AttachmentSourceMenu({
  sourceKey,
  extension,
  source,
  context,
  onAttach,
  captureContext,
}: {
  sourceKey: string
  extension: ExtensionContributions
  source: AttachmentSourceContribution
  context: MountContext
  onAttach?: (attachment: AttachmentResolveResult) => void
  captureContext?: CaptureMountContext
}) {
  const t = useTranslations("extensions.B1")
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState("")
  const [search, setSearch] = useState<SearchState>(IDLE_SEARCH)
  const inputRef = useRef<HTMLInputElement>(null)
  // Bumped by every search and every cleanup: an answer whose number is not
  // the latest is for an older query, a closed menu, or another context.
  const searchSeqRef = useRef(0)

  const { instance, activation } = extension
  const sourceId = source.id
  const title = text(source.title)
  const extensionName = nameOf(extension)
  const currentKey = searchKey(query, context, activation)
  // Items of another query, context or activation are never shown (nor
  // chosen, by click or by Enter): the list waits for the current answer.
  const items = search.key === currentKey ? search.items : []
  const isActivation = useCallback(
    () =>
      useExtensionsStore.getState().extensions.get(instance)?.activation ===
      activation,
    [instance, activation]
  )

  useEffect(() => {
    if (!open) return
    const seq = ++searchSeqRef.current
    // Opening asks for suggestions at once; typing settles first.
    const delay = query === "" ? 0 : ATTACHMENT_SEARCH_DEBOUNCE_MS
    const timer = setTimeout(() => {
      if (seq !== searchSeqRef.current) return
      const key = searchKey(query, context, activation)
      setSearch((previous) => ({
        status: "loading",
        key,
        items: previous.key === key ? previous.items : [],
      }))
      const input: AttachmentSearchInput = { query, ...context }
      contribRequest({
        instance,
        kind: "attachmentSearch",
        id: sourceId,
        input,
      })
        .then((outcome) => {
          if (seq !== searchSeqRef.current || !isActivation()) return
          const result = unwrapCallOutcome(outcome) as AttachmentSearchResult
          setSearch({
            status: "ready",
            key,
            items: result.items.slice(0, MAX_RESULTS),
          })
        })
        .catch((error: unknown) => {
          if (seq !== searchSeqRef.current || !isActivation()) return
          setSearch({
            status: "error",
            key,
            items: [],
            message: extensionCommandErrorMessage(error),
          })
        })
    }, delay)
    return () => {
      clearTimeout(timer)
      searchSeqRef.current += 1
    }
  }, [open, query, context, instance, activation, sourceId, isActivation])

  useEffect(() => {
    if (!open) return
    const raf = requestAnimationFrame(() => {
      inputRef.current?.focus()
    })
    return () => cancelAnimationFrame(raf)
  }, [open])

  const handleOpenChange = useCallback((next: boolean) => {
    setOpen(next)
    if (!next) {
      setQuery("")
      setSearch(IDLE_SEARCH)
    }
  }, [])

  const resolve = useCallback(
    (item: AttachmentItem) => {
      // The callback and the host context the item was chosen with; the
      // menu (and this component) is gone by the time the answer comes.
      const attach = onAttach
      const hostStillThere = captureContext?.() ?? (() => true)
      const current = () => isActivation() && hostStillThere()
      const input: AttachmentResolveInput = { itemId: item.id, ...context }
      contribRequest({
        instance,
        kind: "attachmentResolve",
        id: sourceId,
        input,
      })
        .then((outcome) => {
          if (!current()) return
          const result = unwrapCallOutcome(outcome) as AttachmentResolveResult
          attach?.(result)
        })
        .catch((error: unknown) => {
          if (!current()) return
          console.error("[Extensions] attachment failed:", error)
          toast.error(t("attachFailed", { extension: extensionName }), {
            description: extensionCommandErrorMessage(error),
          })
        })
    },
    [
      onAttach,
      captureContext,
      context,
      instance,
      sourceId,
      isActivation,
      t,
      extensionName,
    ]
  )

  const placeholder = text(source.placeholder) || t("searchPlaceholder")

  return (
    <DropdownMenuSub open={open} onOpenChange={handleOpenChange}>
      <DropdownMenuSubTrigger data-extension-attachment-source={sourceKey}>
        <ExtensionIcon
          icon={source.icon}
          extension={extension}
          fallback={Puzzle}
          className="size-4"
        />
        <span className="min-w-0 flex-1 truncate">{title}</span>
      </DropdownMenuSubTrigger>
      <DropdownMenuSubContent
        className="flex min-w-72 flex-col overflow-hidden p-0"
        style={SUBMENU_STYLE}
      >
        <div className="flex shrink-0 items-center gap-2 border-b border-border/60 px-3 py-2">
          <Search className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          <input
            ref={inputRef}
            type="text"
            role="searchbox"
            aria-label={placeholder}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value)
              // The rows were for the old query: none until the new answer.
              setSearch(IDLE_SEARCH)
            }}
            onKeyDown={(event) => {
              // Arrow/Enter belong to the IME while a candidate is up.
              if (isImeCompositionKey(event)) return
              if (event.key === "ArrowDown") {
                event.preventDefault()
                const container = event.currentTarget.closest(
                  '[data-slot="dropdown-menu-sub-content"]'
                )
                container
                  ?.querySelector<HTMLElement>('[role="menuitem"]')
                  ?.focus()
                return
              }
              if (event.key === "Enter") {
                event.preventDefault()
                // Choose the first item as a click would (which also closes
                // the whole menu).
                event.currentTarget
                  .closest('[data-slot="dropdown-menu-sub-content"]')
                  ?.querySelector<HTMLElement>('[role="menuitem"]')
                  ?.click()
                return
              }
              if (event.key === "Escape" || event.key === "Tab") return
              // Keep the menu's typeahead from taking the letters typed.
              event.stopPropagation()
            }}
            placeholder={placeholder}
            className="flex-1 bg-transparent text-sm outline-none placeholder:text-muted-foreground"
            autoComplete="off"
            spellCheck={false}
          />
        </div>
        <div className="flex-1 overflow-y-auto p-1">
          {search.key === currentKey && search.status === "error" ? (
            <div
              role="alert"
              className="px-3 py-4 text-center text-xs text-destructive"
            >
              <div>{t("searchFailed")}</div>
              <div className="mt-1 break-words text-muted-foreground">
                {search.message}
              </div>
            </div>
          ) : items.length === 0 ? (
            <div
              role="status"
              className="px-3 py-6 text-center text-xs text-muted-foreground"
            >
              {search.key === currentKey && search.status === "ready"
                ? t("searchEmpty")
                : t("searching")}
            </div>
          ) : (
            items.map((item) => (
              <DropdownMenuItem
                key={item.id}
                onClick={() => resolve(item)}
                // Radix focuses an item on pointermove, which fires while
                // scrolling and would take focus from the search box.
                onPointerMove={(event) => event.preventDefault()}
                onPointerLeave={(event) => event.preventDefault()}
                className="hover:bg-accent hover:text-accent-foreground"
              >
                <div className="flex min-w-0 flex-col">
                  <span className="truncate">{item.title}</span>
                  {item.description ? (
                    <span className="truncate text-xs text-muted-foreground">
                      {item.description}
                    </span>
                  ) : null}
                </div>
              </DropdownMenuItem>
            ))
          )}
        </div>
      </DropdownMenuSubContent>
    </DropdownMenuSub>
  )
}
