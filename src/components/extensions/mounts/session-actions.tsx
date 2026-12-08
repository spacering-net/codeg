"use client"

/**
 * Extension actions on a conversation (plan §8.5 `sessionActions`, phase
 * two): buttons in its header, items in its context menu (and the header's
 * "more" menu). The command or panel gets the conversation id.
 *
 * Wired by K2: `<ExtensionSessionHeaderActions>` in
 * `conversation-detail-header.tsx` (before the "more" menu),
 * `<ExtensionSessionMenuItems variant="dropdown">` at the end of that menu,
 * and `<ExtensionSessionMenuItems variant="context">` in the sidebar
 * conversation card's context menu.
 *
 * - Actions come from every active extension (by extension id, then in
 *   manifest order), at most {@link MAX_SESSION_ACTIONS} per extension.
 *   `placements` picks the header (`header`) and/or the menus (`menu`);
 *   none listed means both.
 * - A command runs with the action's `args`, or else the mount point's
 *   context `{ conversationId, folderId }` (decimal strings). A panel opens
 *   as an aux tab when it may show there (the panel offers `workspace` and
 *   the conversation is in a folder workspace, not chat mode, which shows
 *   only Session Details in the aux panel), else as the extension page; the
 *   conversation is made the current one first (the row's click from the
 *   context menu, the header's tab from the header), so the panel sees it.
 * - The header shows at most {@link HEADER_SLOTS} buttons: past that, the
 *   first two and a "more" menu. On a narrow header (container below 32rem,
 *   or a phone) two or more fold into one menu button; below 8rem (a split
 *   pane barely wider than its own "more" button) the extensions' header
 *   triggers are left out so Codeg's own menu stays reachable.
 * - While extensions are off nothing renders and no shell hook runs.
 */

import { useCallback, useMemo } from "react"
import { Puzzle } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { ExtensionIcon } from "@/components/extensions/extension-icon"
import { runExtensionCommand } from "@/components/extensions/run-command"
import {
  useEnabledExtensions,
  useExtensionName,
} from "@/components/extensions/use-extension-ui"
import {
  ContextMenuItem,
  ContextMenuSeparator,
} from "@/components/ui/context-menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useOptionalAuxPanelContext } from "@/contexts/aux-panel-context"
import { useSidebarContext } from "@/contexts/sidebar-context"
import { useTabStore } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useIsMobile } from "@/hooks/use-mobile"
import { isExtensionAuxTab } from "@/lib/aux-panel-tab-order"
import { formatPanelKey } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
} from "@/lib/extensions/types.gen"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  selectExtensionList,
  selectPanel,
  useExtensionsStore,
} from "@/stores/extensions-store"

/** The contract's cap per extension (`MAX_SESSION_ACTIONS`), applied again
 *  here: a layout bound, not a trust one. */
export const MAX_SESSION_ACTIONS = 8

/** One extension's phase-two mount declarations (the snapshot's `mounts`). */
type MountDeclarationsOf = NonNullable<ExtensionContributions["mounts"]>

/** A `sessionActions` entry as the snapshot carries it. */
export type SessionActionDeclaration = NonNullable<
  MountDeclarationsOf["sessionActions"]
>[number]

/** What choosing a mount point's button or item does (`MountAction`). */
export type MountActionDeclaration = SessionActionDeclaration["action"]

/** The context a mount point hands a command that names no `args`: ids as
 *  decimal strings. */
export type MountActionContext = Readonly<Record<string, string | null>>

/** Where an action runs, for opening its panel. */
export interface MountActionTarget {
  /** The folder the conversation or workspace is in; `null` = none. */
  folderId: number | null
  /** Makes the conversation the action is for the current one (run before a
   *  panel opens, so the panel's context is that conversation). */
  openConversation?: () => void
}

/**
 * Whether the aux panel shows a workspace tab for `folderId`: a known folder
 * workspace, not chat mode (the aux panel's rule, `resolveAuxTabView`). A
 * folder not loaded yet may turn out to be a chat: not counted.
 */
function showsWorkspaceTabs(folderId: number | null): boolean {
  if (folderId == null) return false
  const folder = useAppWorkspaceStore
    .getState()
    .allFolders.find((entry) => entry.id === folderId)
  return folder != null && folder.kind !== "chat"
}

/** One action ready to render: an entry of a session or workspace list. */
export interface MountActionEntry {
  /** `<instance>:<action id>`: unique across extensions. */
  key: string
  extension: ExtensionContributions
  icon: string | null
  action: MountActionDeclaration
  /** The action title in the current language (its id when it has none). */
  title: string
  /** The extension name, `null` when it equals the title (then not shown). */
  hint: string | null
}

const NO_ENTRIES: readonly MountActionEntry[] = []

/** Whether an action does something Codeg can do at this mount point. */
function isRunnable(action: MountActionDeclaration): boolean {
  return Boolean(action.command) || Boolean(action.panel)
}

/** The session actions for `placement`, in order. */
function useSessionActionEntries(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  placement: "header" | "menu"
): readonly MountActionEntry[] {
  const text = useExtensionText()
  const nameOf = useExtensionName()
  return useMemo(() => {
    const entries: MountActionEntry[] = []
    for (const extension of selectExtensionList(extensions)) {
      const declared = extension.mounts?.sessionActions ?? []
      if (declared.length === 0) continue
      const name = nameOf(extension)
      for (const declaration of declared.slice(0, MAX_SESSION_ACTIONS)) {
        const placements = declaration.placements
        if (
          placements &&
          placements.length > 0 &&
          !placements.includes(placement)
        ) {
          continue
        }
        if (!isRunnable(declaration.action)) continue
        const title = text(declaration.title).trim() || declaration.id
        entries.push({
          key: `${extension.instance}:${declaration.id}`,
          extension,
          icon: declaration.icon ?? null,
          action: declaration.action,
          title,
          hint: name === title ? null : name,
        })
      }
    }
    return entries.length === 0 ? NO_ENTRIES : entries
  }, [extensions, placement, text, nameOf])
}

/**
 * Runs a mount point's action: the command (with `args`, or else
 * `context`), or opens the panel, as an aux tab when it may show there for
 * `target.folderId`, else as the extension page.
 * `target.openConversation` runs first when a panel opens, so the panel's
 * context is the conversation the action was for; when that switches the
 * active tab, the panel opens a task later, once the switch has settled (the
 * route sync returns a newly active tab to the conversations, and the active
 * folder follows the tab in an effect: opened in the same turn, the page
 * would be left at once and an aux tab reset to Session Details while the
 * previous folder still showed). Needs the workspace shell
 * (route, sidebar); render it only where actions exist. Shared with
 * `workspace-actions.tsx`.
 */
export function useRunMountAction(): (
  entry: MountActionEntry,
  context: MountActionContext,
  target: MountActionTarget
) => void {
  const t = useTranslations("extensions.B3")
  const { setRoute, openConversations } = useWorkbenchRoute()
  const aux = useOptionalAuxPanelContext()
  const { isOpen: drawerOpen, toggle: toggleDrawer } = useSidebarContext()
  const isMobile = useIsMobile()
  return useCallback(
    (
      entry: MountActionEntry,
      context: MountActionContext,
      target: MountActionTarget
    ) => {
      const { extension, action } = entry
      if (action.command) {
        void runExtensionCommand(
          {
            instance: extension.instance,
            command: action.command,
            args: action.args ?? context,
          },
          t("actionFailed")
        )
        return
      }
      if (!action.panel) return
      const panel = selectPanel(
        useExtensionsStore.getState().extensions,
        formatPanelKey(extension.instance, action.panel)
      )
      if (!panel) {
        toast.error(t("panelUnavailable"))
        return
      }
      const key = panel.view.key
      const { placements } = panel.view.panel
      const tab =
        aux != null &&
        placements.includes("workspace") &&
        showsWorkspaceTabs(target.folderId) &&
        isExtensionAuxTab(key)
          ? key
          : null
      if (tab == null && !placements.includes("page")) {
        toast.error(t("panelUnavailable"))
        return
      }
      // On a phone the sidebar is a drawer over the page: close it on the
      // way out, as its own rows do.
      if (isMobile && drawerOpen) toggleDrawer()
      const open = () => {
        if (tab != null && aux != null) {
          openConversations()
          aux.openTab(tab)
          return
        }
        useExtensionsStore.getState().openPage(key)
        setRoute("extension")
      }
      const before = useTabStore.getState().activeTabId
      target.openConversation?.()
      if (useTabStore.getState().activeTabId !== before) {
        window.setTimeout(open, 0)
      } else {
        open()
      }
    },
    [t, setRoute, openConversations, aux, isMobile, drawerOpen, toggleDrawer]
  )
}

/** The icon of an action at `className` size. */
export function MountActionIcon({
  entry,
  className,
}: {
  entry: MountActionEntry
  className: string
}) {
  return (
    <ExtensionIcon
      icon={entry.icon}
      extension={entry.extension}
      fallback={Puzzle}
      className={className}
    />
  )
}

/** An item's label: the title, then the extension name in grey. */
export function MountActionLabel({ entry }: { entry: MountActionEntry }) {
  return (
    <>
      <span className="min-w-0 truncate">{entry.title}</span>
      {entry.hint ? (
        <span className="ms-auto shrink-0 ps-3 text-xs text-muted-foreground">
          {entry.hint}
        </span>
      ) : null}
    </>
  )
}

function sessionContext(
  conversationId: number,
  folderId: number | null
): MountActionContext {
  return {
    conversationId: String(conversationId),
    folderId: folderId == null ? null : String(folderId),
  }
}

export interface ExtensionSessionActionsProps {
  /** The conversation; `null` for a draft that has none yet (nothing shown). */
  conversationId: number | null
  /** Its workspace folder. */
  folderId: number | null
  /**
   * Makes this conversation the current one (the sidebar row's own click;
   * the header's tab), run before an action opens a panel so the panel's
   * context is this conversation.
   */
  onOpenConversation?: () => void
}

/** The extensions' buttons in a conversation's header. */
export function ExtensionSessionHeaderActions({
  conversationId,
  folderId,
  onOpenConversation,
}: ExtensionSessionActionsProps) {
  // The one store read while extensions are off.
  const extensions = useEnabledExtensions()
  if (!extensions || conversationId == null) return null
  return (
    <SessionHeaderActions
      extensions={extensions}
      conversationId={conversationId}
      folderId={folderId}
      onOpenConversation={onOpenConversation}
    />
  )
}

interface SessionActionsBodyProps {
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
  conversationId: number
  folderId: number | null
  onOpenConversation?: () => void
}

function SessionHeaderActions({
  extensions,
  conversationId,
  folderId,
  onOpenConversation,
}: SessionActionsBodyProps) {
  const entries = useSessionActionEntries(extensions, "header")
  if (entries.length === 0) return null
  return (
    <SessionHeaderButtons
      entries={entries}
      context={sessionContext(conversationId, folderId)}
      target={{ folderId, openConversation: onOpenConversation }}
    />
  )
}

/** Same look as the header's "more" button. */
const HEADER_BUTTON_CLASS =
  "flex h-7 w-7 shrink-0 items-center justify-center rounded text-muted-foreground/60 transition-colors hover:text-foreground"

/** Header buttons at most: past it, the first two and a "more" menu. */
export const HEADER_SLOTS = 3

function SessionHeaderButtons({
  entries,
  context,
  target,
}: {
  entries: readonly MountActionEntry[]
  context: MountActionContext
  target: MountActionTarget
}) {
  const t = useTranslations("extensions.B3")
  const run = useRunMountAction()
  const isMobile = useIsMobile()

  const button = (entry: MountActionEntry) => (
    <button
      key={entry.key}
      type="button"
      data-extension-session-action={entry.key}
      className={HEADER_BUTTON_CLASS}
      aria-label={entry.title}
      title={entry.title}
      onClick={() => run(entry, context, target)}
    >
      <MountActionIcon entry={entry} className="size-4" />
    </button>
  )
  // One button takes no more room than the menu would. Below 8rem the
  // header has room for its own "more" button only: the extensions' go.
  if (entries.length === 1) {
    return isMobile ? (
      button(entries[0])
    ) : (
      <div className="flex items-center @max-[8rem]:hidden">
        {button(entries[0])}
      </div>
    )
  }

  const menu = (list: readonly MountActionEntry[], label: string) => (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          data-extension-session-actions-menu=""
          className={HEADER_BUTTON_CLASS}
          aria-label={label}
          title={label}
        >
          <Puzzle className="size-4" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {list.map((entry) => (
          <DropdownMenuItem
            key={entry.key}
            data-extension-session-action={entry.key}
            onSelect={() => run(entry, context, target)}
          >
            <MountActionIcon entry={entry} className="size-4" />
            <MountActionLabel entry={entry} />
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
  const collapsed = menu(entries, t("actionsMenu"))
  if (isMobile) return collapsed
  const fits = entries.length <= HEADER_SLOTS
  const inline = fits ? entries : entries.slice(0, HEADER_SLOTS - 1)
  const overflow = fits ? [] : entries.slice(HEADER_SLOTS - 1)
  // The header row is the `@container`: wide, buttons (and "more" past
  // three); narrow, one menu button. Both are in the DOM, one is
  // `display: none`.
  return (
    <>
      <div
        data-extension-session-buttons=""
        className="hidden items-center @min-[32rem]:flex"
      >
        {inline.map(button)}
        {overflow.length > 0 ? menu(overflow, t("moreActions")) : null}
      </div>
      <div
        data-extension-session-collapsed=""
        className="flex items-center @max-[8rem]:hidden @min-[32rem]:hidden"
      >
        {collapsed}
      </div>
    </>
  )
}

export interface ExtensionSessionMenuItemsProps extends ExtensionSessionActionsProps {
  /** Which menu the items go into: the header's dropdown or a context menu
   *  (the two use different item components). */
  variant: "dropdown" | "context"
}

/** The extensions' items in a conversation's menus, after a separator;
 *  nothing (not even the separator) when there are none. */
export function ExtensionSessionMenuItems({
  conversationId,
  folderId,
  variant,
  onOpenConversation,
}: ExtensionSessionMenuItemsProps) {
  const extensions = useEnabledExtensions()
  if (!extensions || conversationId == null) return null
  return (
    <SessionMenuItems
      extensions={extensions}
      conversationId={conversationId}
      folderId={folderId}
      variant={variant}
      onOpenConversation={onOpenConversation}
    />
  )
}

function SessionMenuItems({
  extensions,
  conversationId,
  folderId,
  variant,
  onOpenConversation,
}: SessionActionsBodyProps & {
  variant: "dropdown" | "context"
  onOpenConversation?: () => void
}) {
  const entries = useSessionActionEntries(extensions, "menu")
  if (entries.length === 0) return null
  return (
    <SessionMenuItemList
      entries={entries}
      context={sessionContext(conversationId, folderId)}
      target={{ folderId, openConversation: onOpenConversation }}
      variant={variant}
    />
  )
}

function SessionMenuItemList({
  entries,
  context,
  target,
  variant,
}: {
  entries: readonly MountActionEntry[]
  context: MountActionContext
  target: MountActionTarget
  variant: "dropdown" | "context"
}) {
  const run = useRunMountAction()
  if (variant === "dropdown") {
    return (
      <>
        <DropdownMenuSeparator />
        {entries.map((entry) => (
          <DropdownMenuItem
            key={entry.key}
            data-extension-session-action={entry.key}
            onSelect={() => run(entry, context, target)}
          >
            <MountActionIcon entry={entry} className="size-4" />
            <MountActionLabel entry={entry} />
          </DropdownMenuItem>
        ))}
      </>
    )
  }
  return (
    <>
      <ContextMenuSeparator />
      {entries.map((entry) => (
        <ContextMenuItem
          key={entry.key}
          data-extension-session-action={entry.key}
          onSelect={() => run(entry, context, target)}
        >
          <MountActionIcon entry={entry} className="size-4" />
          <MountActionLabel entry={entry} />
        </ContextMenuItem>
      ))}
    </>
  )
}
