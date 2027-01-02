"use client"

import { useState, type KeyboardEvent } from "react"
import { X } from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { ConversationStatusDot } from "@/components/conversations/conversation-status-dot"
import {
  FileTabIcon,
  useFileTabLabel,
} from "@/components/files/file-workspace-tab-bar"
import { useTabActions, useTabStore } from "@/contexts/tab-context"
import type { TabItem } from "@/contexts/tab-context"
import {
  useWorkspaceActions,
  useWorkspaceFileTabs,
  useWorkspaceView,
} from "@/contexts/workspace-context"
import type { FileWorkspaceTab } from "@/contexts/workspace-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useAwaitingAnswer } from "@/hooks/use-conversation-attention"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useVisibleConversationTabs } from "@/stores/tab-store"
import type { ConversationStatus } from "@/lib/types"
import { cn } from "@/lib/utils"

const ROW =
  "group flex min-h-10 w-full min-w-0 items-center gap-2 rounded-xl pl-3 pr-1 text-left text-sm transition-colors"

/**
 * Mobile title-bar switcher for the open tabs (mobile has no tab strips): a
 * square with the count inside, opening a list of whatever the screen is
 * showing — the conversation tabs while a conversation is up, the file tabs
 * while the file view is.
 */
export function MobileOpenTabsButton() {
  const t = useTranslations("Folder.folderTitleBar")
  // Remembers which list it was opened for, so it closes by itself when the
  // screen swaps to the other view underneath it (e.g. Back leaving the file
  // view) instead of turning into the other list.
  const [openFor, setOpenFor] = useState<"files" | "conversations" | null>(null)
  const { mode, activePane } = useWorkspaceView()
  const { isConversations } = useWorkbenchRoute()
  // Same predicate as the mobile pane swap (`MobileWorkspaceContent`): the
  // file view is up only on the conversations route with the files pane active.
  const showingFiles =
    isConversations && mode !== "conversation" && activePane !== "conversation"

  const conversationTabs = useVisibleConversationTabs()
  const { fileTabs } = useWorkspaceFileTabs()
  const count = showingFiles ? fileTabs.length : conversationTabs.length
  const label = showingFiles ? t("openFiles") : t("openConversations")
  const kind = showingFiles ? "files" : "conversations"
  const open = openFor === kind
  const setOpen = (next: boolean) => setOpenFor(next ? kind : null)

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          variant="ghost"
          size="icon"
          className="h-8 w-8 shrink-0"
          title={label}
          aria-label={`${label} (${count})`}
        >
          <TabCountIcon count={count} />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        className="w-[min(20rem,calc(100vw-1rem))] gap-1 p-1.5"
      >
        <div className="px-3 pt-1.5 pb-1 text-xs font-medium text-muted-foreground">
          {label}
        </div>
        <div className="flex max-h-[60vh] flex-col gap-0.5 overflow-y-auto">
          {showingFiles ? (
            <FileTabsList tabs={fileTabs} onDone={() => setOpen(false)} />
          ) : (
            <ConversationTabsList
              tabs={conversationTabs}
              onDone={() => setOpen(false)}
            />
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}

/**
 * The count in a square, drawn on the lucide grid (24-unit viewBox, stroke 2)
 * at the `size-4` every other title-bar icon has, so its line weighs the same
 * as theirs; the square is a touch larger than lucide's `Square` (20 units
 * rather than 18) so the number inside stays legible. The number
 * is SVG text centred on the box by geometry, not by font line metrics:
 * `text-anchor="middle"` horizontally, and vertically an alphabetic baseline
 * dropped by half the digits' cap height (≈ 0.36 em) below the centre — what
 * puts lining figures dead centre in WebKit and Blink alike, where an HTML
 * box would centre the font's ascent/descent instead. Fewer digits, larger
 * type.
 */
function TabCountIcon({ count }: { count: number }) {
  const text = count > 99 ? "99+" : String(count)
  const fontSize = text.length === 1 ? 14 : text.length === 2 ? 12 : 8
  return (
    <svg
      aria-hidden
      viewBox="0 0 24 24"
      className="size-4"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <rect x="2" y="2" width="20" height="20" rx="2.5" />
      <text
        x="12"
        y={12 + fontSize * 0.36}
        textAnchor="middle"
        fill="currentColor"
        stroke="none"
        fontSize={fontSize}
        fontWeight={600}
        style={{ fontVariantNumeric: "tabular-nums" }}
      >
        {text}
      </text>
    </svg>
  )
}

/** Enter / Space on a focused row act as a click (not from its close button). */
function activateOnKey(event: KeyboardEvent<HTMLDivElement>) {
  if (event.target !== event.currentTarget) return
  if (event.key !== "Enter" && event.key !== " ") return
  event.preventDefault()
  event.currentTarget.click()
}

function EmptyRow({ text }: { text: string }) {
  return (
    <div className="px-3 py-3 text-center text-sm text-muted-foreground">
      {text}
    </div>
  )
}

function CloseButton({
  label,
  onClose,
}: {
  label: string
  onClose: () => void
}) {
  return (
    <button
      type="button"
      onClick={(event) => {
        event.stopPropagation()
        onClose()
      }}
      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-4xl text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
      aria-label={label}
      title={label}
    >
      <X className="h-3.5 w-3.5" />
    </button>
  )
}

function ConversationTabsList({
  tabs,
  onDone,
}: {
  tabs: TabItem[]
  onDone: () => void
}) {
  const t = useTranslations("Folder.folderTitleBar")
  const activeTabId = useTabStore((s) => s.activeTabId)
  const { switchTab, closeTab } = useTabActions()
  const { openConversations } = useWorkbenchRoute()
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)

  if (tabs.length === 0) return <EmptyRow text={t("noOpenConversations")} />

  return tabs.map((tab) => (
    <ConversationTabRow
      key={tab.id}
      tab={tab}
      active={tab.id === activeTabId}
      folderName={allFolders.find((f) => f.id === tab.folderId)?.name ?? null}
      closeLabel={t("closeTab")}
      onSelect={() => {
        // From a full-page route too: back to the conversations, on this tab.
        openConversations()
        switchTab(tab.id)
        onDone()
      }}
      onClose={() => closeTab(tab.id)}
    />
  ))
}

function ConversationTabRow({
  tab,
  active,
  folderName,
  closeLabel,
  onSelect,
  onClose,
}: {
  tab: TabItem
  active: boolean
  folderName: string | null
  closeLabel: string
  onSelect: () => void
  onClose: () => void
}) {
  const tSidebar = useTranslations("Folder.sidebar")
  // Same marker the tab strip and the sidebar row show for a pending prompt.
  const awaiting = useAwaitingAnswer(tab.conversationId)
  return (
    <div
      role="button"
      tabIndex={0}
      aria-current={active ? "true" : undefined}
      onClick={onSelect}
      onKeyDown={activateOnKey}
      className={cn(
        ROW,
        "cursor-pointer",
        active ? "bg-accent text-foreground" : "hover:bg-accent/60"
      )}
    >
      <ConversationStatusDot
        status={tab.status as ConversationStatus | undefined}
        stopped={tab.stopped}
        attention={awaiting}
        title={awaiting ? tSidebar(`statusAwaiting.${awaiting}`) : undefined}
      />
      <div className="flex min-w-0 flex-1 flex-col py-1">
        <span className="truncate">{tab.title}</span>
        {folderName ? (
          <span className="truncate text-xs text-muted-foreground">
            {folderName}
          </span>
        ) : null}
      </div>
      <CloseButton label={closeLabel} onClose={onClose} />
    </div>
  )
}

function FileTabsList({
  tabs,
  onDone,
}: {
  tabs: FileWorkspaceTab[]
  onDone: () => void
}) {
  const t = useTranslations("Folder.folderTitleBar")
  const { activeFileTabId, previewFileTabIds } = useWorkspaceFileTabs()

  if (tabs.length === 0) return <EmptyRow text={t("noOpenFiles")} />

  return tabs.map((tab) => (
    <FileTabRow
      key={tab.id}
      tab={tab}
      active={tab.id === activeFileTabId}
      previewing={previewFileTabIds.has(tab.id)}
      closeLabel={t("closeTab")}
      onDone={onDone}
    />
  ))
}

function FileTabRow({
  tab,
  active,
  previewing,
  closeLabel,
  onDone,
}: {
  tab: FileWorkspaceTab
  active: boolean
  previewing: boolean
  closeLabel: string
  onDone: () => void
}) {
  const { switchFileTab, closeFileTab } = useWorkspaceActions()
  const label = useFileTabLabel(tab, previewing)
  return (
    <div
      role="button"
      tabIndex={0}
      aria-current={active ? "true" : undefined}
      onClick={() => {
        switchFileTab(tab.id)
        onDone()
      }}
      onKeyDown={activateOnKey}
      title={label.displayHint}
      className={cn(
        ROW,
        "cursor-pointer",
        active ? "bg-accent text-foreground" : "hover:bg-accent/60"
      )}
    >
      <span className="flex shrink-0 text-muted-foreground">
        <FileTabIcon label={label} />
      </span>
      <span
        className={cn(
          "min-w-0 flex-1 truncate py-1",
          label.unloaded && "opacity-60"
        )}
      >
        {label.displayTitle}
        {label.isDirty ? " *" : ""}
      </span>
      <CloseButton label={closeLabel} onClose={() => closeFileTab(tab.id)} />
    </div>
  )
}
