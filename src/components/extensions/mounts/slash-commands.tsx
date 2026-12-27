"use client"

/**
 * Extension slash commands in the message input's `/` menu (plan §8.5
 * `slashCommands`, phase two). Handled in Codeg, never sent to the agent:
 * choosing one asks the extension (`contrib/request` `slashCommand`) and
 * applies its `SlashCommandResult` to the draft (insert, replace, clear), or
 * runs a command / opens a panel.
 *
 * Owner after K2: B1. K2 put `<ExtensionSlashCommandRows>` at the end of the
 * `/` menu in `message-input.tsx`; B1 also makes the menu's visibility and
 * keyboard selection count these rows: the input calls
 * {@link useExtensionSlashCommandRows} itself (its rows are part of the
 * menu's merged list, and a chosen command's answer must outlive the menu,
 * which closes on choosing) and hands the rows to the component.
 *
 * Also the small pieces the other composer mount points of this file's
 * stream share: {@link mountsOf}, {@link useMountContext}; and the panel
 * opener every mount point uses (session and workspace actions too):
 * {@link useOpenExtensionPanel}.
 */

import { useCallback, useLayoutEffect, useMemo, useRef } from "react"
import { useTranslations } from "next-intl"
import { Puzzle } from "lucide-react"
import { toast } from "sonner"

import { useOptionalAuxPanelTabs } from "@/contexts/aux-panel-context"
import { useOptionalSidebarToggle } from "@/contexts/sidebar-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { ExtensionIcon } from "@/components/extensions/extension-icon"
import {
  extensionCommandErrorMessage,
  runExtensionCommand,
} from "@/components/extensions/run-command"
import {
  useEnabledExtensions,
  useExtensionName,
  useExtensionUiEnabled,
} from "@/components/extensions/use-extension-ui"
import { useIsMobile } from "@/hooks/use-mobile"
import { isExtensionAuxTab } from "@/lib/aux-panel-tab-order"
import { contribRequest } from "@/lib/extensions/api"
import { unwrapCallOutcome } from "@/lib/extensions/errors"
import { formatPanelKey } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
  MountDeclarations,
  SlashCommandContribution,
  SlashCommandInput,
  SlashCommandResult,
  SlashCommandScope,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { selectPanel, useExtensionsStore } from "@/stores/extensions-store"

/** The most slash commands one extension may declare (the contract's
 *  `MAX_SLASH_COMMANDS`); the menu lists no more. */
export const MAX_EXTENSION_SLASH_COMMANDS = 16

// ---------------------------------------------------------------------------
// Shared by the composer mount points
// ---------------------------------------------------------------------------

/**
 * An extension's phase-two mount declarations from the snapshot. The
 * generated `ExtensionContributions` gains `mounts` when CP2.0 regenerates
 * `types.gen.ts`; until then it is read through this widening (which stays
 * correct afterwards).
 */
export function mountsOf(
  extension: ExtensionContributions
): MountDeclarations | null {
  return (
    (
      extension as ExtensionContributions & {
        mounts?: MountDeclarations | null
      }
    ).mounts ?? null
  )
}

/** The context a composer mount point sends: ids as strings, absent ones
 *  left out. */
export interface MountContext {
  /** The conversation, when the input belongs to one that exists. */
  conversationId?: string
  /** The workspace folder, when the input has one. */
  folderId?: string
}

/**
 * The input's context as the extensions get it: the conversation only when
 * it exists (a draft's id is not positive), the folder's id looked up by
 * its path.
 */
export function useMountContext(
  conversationId: number | null,
  folderPath: string | null
): MountContext {
  const folderId = useAppWorkspaceStore((state) =>
    folderPath == null
      ? null
      : (state.allFolders.find((folder) => folder.path === folderPath)?.id ??
        null)
  )
  return useMemo(() => {
    const context: MountContext = {}
    if (conversationId != null && conversationId > 0) {
      context.conversationId = String(conversationId)
    }
    if (folderId != null) context.folderId = String(folderId)
    return context
  }, [conversationId, folderId])
}

/** Where a panel is opened for (the shared {@link useOpenExtensionPanel}). */
export interface OpenExtensionPanelTarget {
  /** The folder the conversation, input or workspace is in; `null` = none. */
  folderId: number | null
  /** Makes the conversation the action is for the current one (run before a
   *  panel opens, so the panel's context is that conversation). Returns
   *  whether that made another tab active: the panel then opens a task
   *  later. */
  openConversation?: () => boolean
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

/**
 * Opens one of an extension's panels, for every mount point (composer
 * buttons and slash commands, session and workspace actions): as an aux tab
 * when the panel offers `workspace`, the caller sits in the workbench (aux
 * panel provider) and `target.folderId` is a folder workspace (not chat
 * mode, which shows only Session Details in the aux panel); else as the
 * extension page when it offers `page` and there is a workbench route.
 * Returns whether it opens; a panel that is not contributed now, or can open
 * neither way here, opens nothing (the caller says so).
 *
 * On a phone the sidebar drawer closes on the way out, as its own rows do.
 * `target.openConversation` runs first, so the panel's context is the
 * conversation the action was for; when it says that switched the active
 * tab, the panel opens a task later, once the switch has settled (the route sync
 * returns a newly active tab to the conversations, and the active folder
 * follows the tab in an effect: opened in the same turn, the page would be
 * left at once and an aux tab reset to Session Details while the previous
 * folder still showed).
 *
 * The shell contexts are optional (an input may render outside the
 * workbench) and read at call time, so the callback is stable and a late
 * answer sees the current ones. Their width-free parts: the caller (every
 * composer) does not re-render on each step of a sidebar or panel drag.
 */
export function useOpenExtensionPanel(): (
  instance: InstanceId,
  panel: string,
  target: OpenExtensionPanelTarget
) => boolean {
  const route = useOptionalWorkbenchRoute()
  const aux = useOptionalAuxPanelTabs()
  const sidebar = useOptionalSidebarToggle()
  const isMobile = useIsMobile()
  const latestRef = useRef({ route, aux, sidebar, isMobile })
  useLayoutEffect(() => {
    latestRef.current = { route, aux, sidebar, isMobile }
  })
  return useCallback(
    (instance: InstanceId, panel: string, target: OpenExtensionPanelTarget) => {
      const entry = selectPanel(
        useExtensionsStore.getState().extensions,
        formatPanelKey(instance, panel)
      )
      if (!entry) return false
      const {
        route: currentRoute,
        aux: currentAux,
        sidebar: currentSidebar,
        isMobile: phone,
      } = latestRef.current
      const key = entry.view.key
      const { placements } = entry.view.panel
      const tab =
        currentAux != null &&
        placements.includes("workspace") &&
        showsWorkspaceTabs(target.folderId) &&
        isExtensionAuxTab(key)
          ? key
          : null
      if (tab == null && !(placements.includes("page") && currentRoute)) {
        return false
      }
      if (phone && currentSidebar?.isOpen) currentSidebar.toggle()
      const open = () => {
        if (tab != null && currentAux != null) {
          currentRoute?.openConversations()
          currentAux.openTab(tab)
          return
        }
        if (!currentRoute) return
        useExtensionsStore.getState().openPage(key)
        currentRoute.setRoute("extension")
      }
      if (target.openConversation?.()) {
        window.setTimeout(open, 0)
      } else {
        open()
      }
      return true
    },
    []
  )
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/** One extension command of the `/` menu. */
export interface ExtensionSlashCommandRow {
  /** Unique in the menu: `<instance>/<id>`. */
  key: string
  extension: ExtensionContributions
  command: SlashCommandContribution
  /** The title in the current language. */
  title: string
  /** The description in the current language (`""` without one). */
  description: string
  /** The extension's name, shown at the row's end. */
  extensionName: string
}

/** What the input passes when it asks for a chosen command. */
export interface ExtensionSlashCommandRequest {
  /** What followed `/name ` in the input. */
  args: string
  /** The whole draft, as it was when the command was chosen. */
  draft: string
  /** Applies this request's draft result instead of the hook's `onResult`
   *  (each request carries its own insertion spot). */
  onResult?: (result: SlashCommandResult) => void
  /** Called when the extension fails the request (an error answer, a
   *  timeout, a transport failure) while the host is still current, after
   *  the error toast: the input puts the removed `/name args` text back. */
  onError?: () => void
}

/**
 * Captures the host's context when a request is sent; the returned check
 * says whether the host is still there (same tab, same workspace, still
 * mounted). A late answer is dropped when it says no.
 */
export type CaptureMountContext = () => () => boolean

export interface UseExtensionSlashCommandRowsOptions {
  /** What follows `/` in the draft so far. */
  filter: string
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** Whether the rows are wanted now (the `/` menu is open on `/`). Default
   *  `true`; `available` is computed either way. */
  active?: boolean
  /** Applies a chosen command's `clear`, `insertText` or `replaceDraft`
   *  result to the draft. `runCommand` and `openPanel` are handled here. */
  onResult?: (result: SlashCommandResult) => void
  /** The host's own context check, on top of the conversation, folder,
   *  activation and mount checks made here. */
  captureContext?: CaptureMountContext
}

export interface ExtensionSlashCommands {
  /** The matching rows, in extension order (each extension's in its
   *  declared order, names starting with the filter first). Empty while
   *  extensions are off or `active` is false. */
  rows: ExtensionSlashCommandRow[]
  /** Whether any extension command is offered here, whatever the filter:
   *  the `/` menu stays open on it even when the agent has no commands. */
  available: boolean
  /** Asks the row's extension for the command's result and applies it.
   *  Nothing is sent to the agent. A late answer (the input moved to another
   *  conversation, the extension's activation changed, the host unmounted)
   *  is dropped. */
  choose: (
    row: ExtensionSlashCommandRow,
    request: ExtensionSlashCommandRequest
  ) => void
}

function inScope(
  scope: SlashCommandScope | undefined,
  conversationId: number | null,
  folderPath: string | null
): boolean {
  switch (scope ?? "any") {
    case "workspace":
      return folderPath != null
    case "conversation":
      return conversationId != null && conversationId > 0
    default:
      return true
  }
}

/** The extension commands of the `/` menu, and choosing one. */
export function useExtensionSlashCommandRows({
  filter,
  conversationId,
  folderPath,
  active = true,
  onResult,
  captureContext,
}: UseExtensionSlashCommandRowsOptions): ExtensionSlashCommands {
  const extensions = useEnabledExtensions()
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const t = useTranslations("extensions.B1")
  const openPanel = useOpenExtensionPanel()
  const context = useMountContext(conversationId, folderPath)

  // Every command offered here, whatever the filter.
  const offered = useMemo(() => {
    if (!extensions) return []
    const list: Array<{
      extension: ExtensionContributions
      command: SlashCommandContribution
    }> = []
    for (const extension of extensions.values()) {
      const commands = mountsOf(extension)?.slashCommands ?? []
      for (const command of commands.slice(0, MAX_EXTENSION_SLASH_COMMANDS)) {
        if (inScope(command.scope, conversationId, folderPath)) {
          list.push({ extension, command })
        }
      }
    }
    return list
  }, [extensions, conversationId, folderPath])

  const rows = useMemo(() => {
    if (!active || offered.length === 0) return []
    const needle = filter.trim().toLowerCase()
    const leading: ExtensionSlashCommandRow[] = []
    const rest: ExtensionSlashCommandRow[] = []
    for (const { extension, command } of offered) {
      const name = command.name.toLowerCase()
      const title = text(command.title)
      if (
        needle &&
        !name.includes(needle) &&
        !title.toLowerCase().includes(needle)
      ) {
        continue
      }
      const row: ExtensionSlashCommandRow = {
        key: `${extension.instance}/${command.id}`,
        extension,
        command,
        title,
        description: text(command.description),
        extensionName: nameOf(extension),
      }
      if (!needle || name.startsWith(needle)) leading.push(row)
      else rest.push(row)
    }
    return [...leading, ...rest]
  }, [active, offered, filter, text, nameOf])

  // What an answer is checked against when it arrives.
  const latestRef = useRef({
    conversationId,
    folderPath,
    onResult,
    captureContext,
  })
  // Updated at commit, so an answer arriving right after a change sees it.
  useLayoutEffect(() => {
    latestRef.current = { conversationId, folderPath, onResult, captureContext }
  })
  const mountedRef = useRef(true)
  useLayoutEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const choose = useCallback(
    (row: ExtensionSlashCommandRow, request: ExtensionSlashCommandRequest) => {
      const { instance, activation } = row.extension
      const sentFor = latestRef.current
      const hostStillThere = sentFor.captureContext?.() ?? (() => true)
      const applyDraft = request.onResult ?? sentFor.onResult
      const extensionName = nameOf(row.extension)
      const current = () =>
        mountedRef.current &&
        latestRef.current.conversationId === sentFor.conversationId &&
        latestRef.current.folderPath === sentFor.folderPath &&
        hostStillThere() &&
        useExtensionsStore.getState().extensions.get(instance)?.activation ===
          activation
      const input: SlashCommandInput = {
        args: request.args,
        draft: request.draft,
        ...context,
      }
      const apply = (result: SlashCommandResult) => {
        switch (result.kind) {
          case "runCommand":
            void runExtensionCommand(
              { instance, command: result.command, args: result.args },
              t("commandFailed", { extension: extensionName })
            )
            return
          case "openPanel":
            if (
              !openPanel(instance, result.panel, {
                folderId:
                  context.folderId == null ? null : Number(context.folderId),
              })
            ) {
              toast.error(t("panelUnavailable", { extension: extensionName }))
            }
            return
          case "clear":
          case "insertText":
          case "replaceDraft":
            applyDraft?.(result)
            return
        }
      }
      // Only the request's own failure (an error answer, a timeout, the
      // transport) counts as the command failing; applying a result that
      // came back is not undone.
      contribRequest({
        instance,
        kind: "slashCommand",
        id: row.command.id,
        input,
      })
        .then((outcome) => unwrapCallOutcome(outcome) as SlashCommandResult)
        .then(
          (result) => {
            if (!current()) return
            apply(result)
          },
          (error: unknown) => {
            if (!current()) return
            console.error("[Extensions] slash command failed:", error)
            toast.error(
              t("slashFailed", {
                extension: extensionName,
                name: row.command.name,
              }),
              { description: extensionCommandErrorMessage(error) }
            )
            request.onError?.()
          }
        )
        .catch((error: unknown) => {
          console.error("[Extensions] slash command result failed:", error)
        })
    },
    [context, nameOf, openPanel, t]
  )

  return { rows, available: offered.length > 0, choose }
}

/** Which row of the `/` menu's merged list `index` is: the list is the
 *  agent's commands, then the disk skills, then the extension rows. */
export type SlashMenuEntry =
  | { kind: "command"; index: number }
  | { kind: "skill"; index: number }
  | { kind: "extension"; row: ExtensionSlashCommandRow }

export function slashMenuEntryAt(
  index: number,
  counts: { commands: number; skills: number },
  extensionRows: readonly ExtensionSlashCommandRow[]
): SlashMenuEntry | null {
  if (index < 0) return null
  if (index < counts.commands) return { kind: "command", index }
  if (index < counts.commands + counts.skills) {
    return { kind: "skill", index: index - counts.commands }
  }
  const row = extensionRows[index - counts.commands - counts.skills]
  return row ? { kind: "extension", row } : null
}

// ---------------------------------------------------------------------------
// Component
// ---------------------------------------------------------------------------

export interface ExtensionSlashCommandRowsProps {
  /** What follows `/` in the draft so far. */
  filter: string
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** The whole draft (sent as `draft`). B1 passes it. */
  draft?: string
  /** Applies a chosen command's validated result to the draft. B1 wires
   *  it. */
  onResult?: (result: SlashCommandResult) => void
  /** The rows to show, from the host's own
   *  {@link useExtensionSlashCommandRows} (so they match its keyboard
   *  selection); default: the component's own. */
  rows?: readonly ExtensionSlashCommandRow[]
  /** The highlighted row, as an index into these rows (`null` or out of
   *  range: none). */
  selectedIndex?: number | null
  /** Called when a row is clicked, instead of the component asking the
   *  extension itself (the host removes the `/name` text first). */
  onChoose?: (row: ExtensionSlashCommandRow) => void
}

/** The extension rows of the `/` menu; nothing while extensions are off. */
export function ExtensionSlashCommandRows({
  filter,
  conversationId,
  folderPath,
  draft,
  onResult,
  rows: hostRows,
  selectedIndex = null,
  onChoose,
}: ExtensionSlashCommandRowsProps) {
  const enabled = useExtensionUiEnabled()
  const own = useExtensionSlashCommandRows({
    filter,
    conversationId,
    folderPath,
    active: hostRows === undefined,
    onResult,
  })
  if (!enabled) return null
  const rows = hostRows ?? own.rows
  if (rows.length === 0) return null
  return (
    <>
      {rows.map((row, i) => (
        <button
          key={row.key}
          type="button"
          data-slash-row=""
          data-decor-part="menuItem"
          data-active={i === selectedIndex}
          data-extension-slash-command={row.key}
          className={cn(
            "flex w-full items-center gap-2 rounded-lg px-3 py-2 text-left text-sm",
            i === selectedIndex
              ? "bg-accent text-accent-foreground"
              : "hover:bg-muted"
          )}
          onMouseDown={(event) => {
            event.preventDefault()
            if (onChoose) onChoose(row)
            else own.choose(row, { args: "", draft: draft ?? "" })
          }}
        >
          <ExtensionIcon
            icon={row.extension.icon}
            extension={row.extension}
            fallback={Puzzle}
            className="size-4 shrink-0 text-primary/80"
          />
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <span className="shrink-0 font-medium">/{row.command.name}</span>
            <span
              className="min-w-0 flex-1 truncate text-xs text-muted-foreground"
              title={row.description || undefined}
            >
              {row.title}
            </span>
          </div>
          <span className="max-w-32 shrink-0 truncate text-2xs text-muted-foreground">
            {row.extensionName}
          </span>
        </button>
      ))}
    </>
  )
}
