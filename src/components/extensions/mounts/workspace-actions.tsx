"use client"

/**
 * Extension buttons in the workspace header (plan §8.5 `workspaceActions`,
 * phase two). The command or panel gets the folder id. On narrow screens
 * (and in the mobile title bar) they collapse into a menu.
 *
 * Wired by K2: `<ExtensionWorkspaceActions>` first in the desktop right edge
 * chrome's button cluster and `compact` first in the mobile folder title
 * bar's right cluster (both on the conversations route only), and
 * `useExtensionWorkspaceActionsWidth()` in every `rightChromeReserve` caller
 * and the cluster's own `rightChromeClusterWidth`.
 *
 * - Actions come from every active extension (by extension id, then in
 *   manifest order), at most {@link MAX_WORKSPACE_ACTIONS} per extension, for
 *   the current folder; none without one.
 * - Desktop: up to {@link DESKTOP_SLOTS} slots of `h-6 w-6` + `gap-1`
 *   ({@link SLOT_WIDTH} px at 100% zoom). Up to that many actions get a
 *   button each; past it the first `DESKTOP_SLOTS - 1` keep theirs and the
 *   rest go into one "more" menu button. Below {@link NARROW_DESKTOP} two or
 *   more actions fold into one menu button. While the aux panel is open the
 *   cluster sits over it, so only the slots that fit inside the panel's
 *   minimum width are used; when not even one does (Windows/Linux, whose
 *   minimum just clears the built-in cluster and caption strip), every
 *   action still folds into one menu button rather than going away (the
 *   panel is not widened for it). The width hook counts exactly the slots
 *   drawn, so the cluster and the columns' reserve grow together and the
 *   cluster's drag head keeps its width.
 * - A chat-mode folder counts as no folder (its folder chrome is hidden).
 * - `compact` (mobile title bar): one menu button with every action.
 */

import { Ellipsis, Puzzle } from "lucide-react"
import { createContext, useContext, useMemo } from "react"
import { useTranslations } from "next-intl"

import {
  MountActionIcon,
  MountActionLabel,
  useRunMountAction,
  type MountActionContext,
  type MountActionEntry,
} from "@/components/extensions/mounts/session-actions"
import {
  useEnabledExtensions,
  useExtensionName,
} from "@/components/extensions/use-extension-ui"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useOptionalAuxPanelContext } from "@/contexts/aux-panel-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useZoomLevel } from "@/hooks/use-appearance"
import { useMediaQuery } from "@/hooks/use-media-query"
import { useIsMobile } from "@/hooks/use-mobile"
import { usePlatform } from "@/hooks/use-platform"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
} from "@/lib/extensions/types.gen"
import { isDesktop } from "@/lib/platform"
import type { FolderDetail } from "@/lib/types"
import { rightChromeReserve } from "@/lib/window-chrome"
import { selectExtensionList } from "@/stores/extensions-store"

/** The contract's cap per extension (`MAX_WORKSPACE_ACTIONS`), applied again
 *  here: a layout bound, not a trust one. */
export const MAX_WORKSPACE_ACTIONS = 4

/** Desktop slots at most: buttons, plus the "more" menu past them. */
export const DESKTOP_SLOTS = 3

/** One slot in the desktop cluster at 100% zoom: an `h-6 w-6` button and
 *  the cluster's `gap-1`. */
export const SLOT_WIDTH = 28

/** A desktop window this narrow folds the buttons into one menu. */
export const NARROW_DESKTOP = "(max-width: 1023px)"

/** A `workspaceActions` entry as the snapshot carries it. */
type WorkspaceActionDeclaration = NonNullable<
  NonNullable<ExtensionContributions["mounts"]>["workspaceActions"]
>[number]

/** The declared actions Codeg shows, per extension in order. */
function shownDeclarations(
  extension: ExtensionContributions
): WorkspaceActionDeclaration[] {
  const declared = extension.mounts?.workspaceActions ?? []
  return declared
    .slice(0, MAX_WORKSPACE_ACTIONS)
    .filter(
      (declaration) =>
        Boolean(declaration.action.command) || Boolean(declaration.action.panel)
    )
}

function countWorkspaceActions(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): number {
  let count = 0
  for (const extension of extensions.values()) {
    count += shownDeclarations(extension).length
  }
  return count
}

/**
 * How the desktop cluster draws `count` actions in at most `slots` slots
 * (capped at {@link DESKTOP_SLOTS}): nothing without an action; no slot
 * (an open aux panel too narrow for one), still one menu with every action
 * so they stay reachable; one action, its button; a narrow window or a
 * single slot, one menu; else a button each while they fit, then
 * `slots - 1` buttons and a "more" menu.
 */
export function desktopActionLayout(
  count: number,
  narrow: boolean,
  slots: number = DESKTOP_SLOTS
): { buttons: number; menu: boolean } {
  const budget = Math.max(0, Math.min(slots, DESKTOP_SLOTS))
  if (count <= 0) return { buttons: 0, menu: false }
  if (budget === 0) return { buttons: 0, menu: true }
  if (count === 1) return { buttons: 1, menu: false }
  if (narrow || budget === 1) return { buttons: 0, menu: true }
  if (count <= budget) return { buttons: count, menu: false }
  return { buttons: budget - 1, menu: true }
}

/**
 * The desktop slots the cluster may use. With the aux panel open the
 * cluster (and, on Windows/Linux, the caption strip beside it) floats over
 * the panel. The panel is drawn narrower than its stored width when the
 * window is short of room, but never below its minimum: only the slots that
 * fit inside that minimum, so the overlay never spills over the middle
 * column. On Windows/Linux, whose minimum just clears the built-in cluster
 * and caption strip, that is none; `desktopActionLayout` then still keeps
 * one menu button, which may reach past a panel drawn at its minimum.
 */
function useDesktopSlotBudget(): number {
  const aux = useOptionalAuxPanelContext()
  const { isWindows, isLinux } = usePlatform()
  const { zoomLevel } = useZoomLevel()
  if (!aux?.isOpen) return DESKTOP_SLOTS
  const base = rightChromeReserve(
    isDesktop() && (isWindows || isLinux),
    zoomLevel
  )
  const slot = (SLOT_WIDTH * zoomLevel) / 100
  return Math.max(
    0,
    Math.min(DESKTOP_SLOTS, Math.floor((aux.minWidth - base) / slot))
  )
}

/** A folder the workspace actions act on: not a chat-mode folder. */
function isWorkspaceFolder(
  folder: FolderDetail | null | undefined
): folder is FolderDetail {
  return folder != null && folder.kind !== "chat"
}

const NO_ENTRIES: readonly MountActionEntry[] = []

function useWorkspaceActionEntries(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): readonly MountActionEntry[] {
  const text = useExtensionText()
  const nameOf = useExtensionName()
  return useMemo(() => {
    const entries: MountActionEntry[] = []
    for (const extension of selectExtensionList(extensions)) {
      const declared = shownDeclarations(extension)
      if (declared.length === 0) continue
      const name = nameOf(extension)
      for (const declaration of declared) {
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
  }, [extensions, text, nameOf])
}

export interface ExtensionWorkspaceActionsProps {
  /** Everything in one menu button (mobile, narrow). */
  compact?: boolean
}

/**
 * How wide (px at 100% zoom) the extensions' buttons make the desktop right
 * edge cluster: `rightChromeClusterWidth` and every `rightChromeReserve`
 * caller add it, so tabs never run under the buttons. 0 while extensions are
 * off or nothing is shown (another route, no folder, a phone, no actions).
 */
export function useExtensionWorkspaceActionsWidth(): number {
  const extensions = useEnabledExtensions()
  // Optional: a caller outside the workbench (tests, other windows) has no
  // cluster to widen.
  const route = useOptionalWorkbenchRoute()
  const { activeFolder } = useActiveFolder()
  const isMobile = useIsMobile()
  const narrow = useMediaQuery(NARROW_DESKTOP)
  const slots = useDesktopSlotBudget()
  const count = useMemo(
    () => (extensions ? countWorkspaceActions(extensions) : 0),
    [extensions]
  )
  if (
    !extensions ||
    !route?.isConversations ||
    !isWorkspaceFolder(activeFolder) ||
    isMobile
  ) {
    return 0
  }
  const layout = desktopActionLayout(count, narrow, slots)
  return (layout.buttons + (layout.menu ? 1 : 0)) * SLOT_WIDTH
}

/**
 * How far (px) the extensions' buttons push the right edge overlay past the
 * left edge of the aux panel drawn `auxDrawnWidth` px wide (`null`: closed).
 * With no slot to spare over the aux panel (Windows/Linux, whose minimum
 * just clears the built-in overlay) the one menu button still shows, and the
 * panel may be drawn that narrow. Only what the extensions add counts: the
 * built-in overlay already fits. Computed once by the workspace shell, which
 * knows the drawn width, and handed down with
 * {@link ExtensionAuxOverhangProvider}.
 */
export function useExtensionWorkspaceActionsAuxOverhangFor(
  auxDrawnWidth: number | null
): number {
  const extra = useExtensionWorkspaceActionsWidth()
  const { isWindows, isLinux } = usePlatform()
  const { zoomLevel } = useZoomLevel()
  if (extra === 0 || auxDrawnWidth == null) return 0
  const winLinux = isDesktop() && (isWindows || isLinux)
  const floor = Math.max(auxDrawnWidth, rightChromeReserve(winLinux, zoomLevel))
  return Math.max(0, rightChromeReserve(winLinux, zoomLevel, extra) - floor)
}

const AuxOverhangContext = createContext(0)

/** Hands the shell's {@link useExtensionWorkspaceActionsAuxOverhangFor} to
 *  the middle column's corner reserves. */
export const ExtensionAuxOverhangProvider = AuxOverhangContext.Provider

/**
 * What the middle column's right corner reserves while the aux panel is
 * open: the overlay's reach past the panel as drawn (0 outside the shell, or
 * while nothing reaches past it), so the overlay's drag region never sits
 * over that column's controls. Changes only when that reach does, not on
 * every aux resize step.
 */
export function useExtensionWorkspaceActionsAuxOverhang(): number {
  return useContext(AuxOverhangContext)
}

/** The extensions' workspace header buttons for the current folder. */
export function ExtensionWorkspaceActions({
  compact = false,
}: ExtensionWorkspaceActionsProps) {
  // The one store read while extensions are off.
  const extensions = useEnabledExtensions()
  if (!extensions) return null
  return <WorkspaceActions extensions={extensions} compact={compact} />
}

function WorkspaceActions({
  extensions,
  compact,
}: {
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
  compact: boolean
}) {
  const { activeFolder } = useActiveFolder()
  const entries = useWorkspaceActionEntries(extensions)
  const narrow = useMediaQuery(NARROW_DESKTOP)
  const slots = useDesktopSlotBudget()
  if (!isWorkspaceFolder(activeFolder) || entries.length === 0) return null
  return (
    <WorkspaceActionButtons
      entries={entries}
      folderId={activeFolder.id}
      compact={compact}
      narrow={narrow}
      slots={slots}
    />
  )
}

/** The cluster's own button look (`RightEdgeChrome`, `FolderTitleBar`). */
const DESKTOP_BUTTON_CLASS =
  "h-6 w-6 hover:bg-foreground/10 hover:text-foreground/80 dark:hover:bg-foreground/10"
const DESKTOP_ICON_CLASS = "h-3.5 w-3.5"
const COMPACT_BUTTON_CLASS = "h-8 w-8 shrink-0"
const COMPACT_ICON_CLASS = "h-4 w-4"

function WorkspaceActionButtons({
  entries,
  folderId,
  compact,
  narrow,
  slots,
}: {
  entries: readonly MountActionEntry[]
  folderId: number
  compact: boolean
  narrow: boolean
  slots: number
}) {
  const t = useTranslations("extensions.B3")
  const run = useRunMountAction()
  const buttonClass = compact ? COMPACT_BUTTON_CLASS : DESKTOP_BUTTON_CLASS
  const iconClass = compact ? COMPACT_ICON_CLASS : DESKTOP_ICON_CLASS

  const context: MountActionContext = { folderId: String(folderId) }
  const options = { folderId }
  const layout = compact
    ? { buttons: 0, menu: true }
    : desktopActionLayout(entries.length, narrow, slots)
  const own = entries.slice(0, layout.buttons)
  const inMenu = entries.slice(layout.buttons)
  // Everything in the menu: the extensions' menu; the overflow: "more".
  const menuLabel = layout.buttons === 0 ? t("actionsMenu") : t("moreActions")
  const MenuIcon = layout.buttons === 0 ? Puzzle : Ellipsis

  return (
    <>
      {own.map((entry) => (
        <Button
          key={entry.key}
          variant="ghost"
          size="icon"
          data-extension-workspace-action={entry.key}
          className={buttonClass}
          aria-label={entry.title}
          title={entry.title}
          onClick={() => run(entry, context, options)}
        >
          <MountActionIcon entry={entry} className={iconClass} />
        </Button>
      ))}
      {layout.menu && inMenu.length > 0 ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="icon"
              data-extension-workspace-actions-menu=""
              className={buttonClass}
              aria-label={menuLabel}
              title={menuLabel}
            >
              <MenuIcon className={iconClass} />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            {inMenu.map((entry) => (
              <DropdownMenuItem
                key={entry.key}
                data-extension-workspace-action={entry.key}
                onSelect={() => run(entry, context, options)}
              >
                <MountActionIcon entry={entry} className="size-4" />
                <MountActionLabel entry={entry} />
              </DropdownMenuItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>
      ) : null}
    </>
  )
}
