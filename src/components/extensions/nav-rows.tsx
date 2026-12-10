"use client"

/**
 * The sidebar navigation rows of extension pages (plan §8.2 "侧栏导航入口"):
 * one row per extension whose panel declares `nav`, after the built-in rows,
 * by extension id; the same rows in the status bar's quick actions menu, and
 * a visibility switch each under "Extensions" in the sidebar display options
 * (key `ext:<instance>:<panel>`, kept while the extension is away). Wired
 * into `sidebar.tsx`, `quick-actions-menu.tsx` and
 * `sidebar-view-mode-storage.ts`. Export names and shapes are final.
 *
 * The sidebar draws its rows with its own private `SidebarNavButton`
 * (`ExtensionSidebarNavRows`' `renderRow`); the quick actions rows and the
 * visibility switches are drawn here. While the switch is off each of these
 * follows the switch alone.
 */

import { Fragment, useCallback, useMemo, type ReactNode } from "react"
import { Puzzle } from "lucide-react"
import { useTranslations } from "next-intl"

import { LabelWithHint } from "@/components/layout/label-with-hint"
import { MENU_ICON, MenuRow } from "@/components/layout/status-bar-menu-rows"
import {
  DropdownMenuCheckboxItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
} from "@/components/ui/dropdown-menu"
import { useSidebarContext } from "@/contexts/sidebar-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useIsMobile } from "@/hooks/use-mobile"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
  NavBadgeTone,
  PanelKey,
} from "@/lib/extensions/types.gen"
import {
  isExtensionNavItemKey,
  isExtensionNavItemVisible,
  isNavItemVisible,
  type ExtensionNavItemKey,
  type SidebarNavItemVisibility,
} from "@/lib/sidebar-view-mode-storage"
import { cn } from "@/lib/utils"
import { selectNavEntries, useExtensionsStore } from "@/stores/extensions-store"

import { ExtensionIcon } from "./extension-icon"
import {
  nameHint,
  useEnabledExtensions,
  useExtensionName,
} from "./use-extension-ui"

/** One row, ready to render. */
export interface ExtensionNavRow {
  /** The panel key; also the visibility preference key. */
  key: PanelKey
  instance: InstanceId
  /** The panel title in the current language. */
  title: string
  /** The extension name in the current language; `null` when the title
   *  already says it (`nameHint`; then it is not shown). */
  hint: string | null
  /** For `<ExtensionIcon>`. */
  extension: ExtensionContributions
  icon: string | null
  /** Count above 0, or `null` (no badge). */
  badge: { count: number; tone: NavBadgeTone } | null
}

const NO_ROWS: readonly ExtensionNavRow[] = []

/** The rows, in order. Empty while the switch is off. */
export function useExtensionNavRows(): readonly ExtensionNavRow[] {
  // Gated on the switch (see `useEnabledExtensions`); the badges as they
  // are now come from `navBadges`, which only badge pushes move.
  const extensions = useEnabledExtensions()
  const navBadges = useExtensionsStore((state) => state.navBadges)
  const text = useExtensionText()
  const nameOf = useExtensionName()
  return useMemo(() => {
    if (!extensions) return NO_ROWS
    const entries = selectNavEntries(extensions, navBadges)
    if (entries.length === 0) return NO_ROWS
    return entries.map(({ extension, view, badge }): ExtensionNavRow => {
      const title = text(view.panel.title).trim() || view.panel.id
      const name = nameOf(extension)
      return {
        key: view.key,
        instance: extension.instance,
        title,
        hint: nameHint(name, title),
        extension,
        icon: view.panel.icon ?? null,
        badge:
          badge && badge.count > 0
            ? { count: badge.count, tone: badge.tone }
            : null,
      }
    })
  }, [extensions, navBadges, text, nameOf])
}

/**
 * Opens an extension page: remembers it in the store (`openPage`), switches
 * to the `extension` route, and closes the mobile sidebar drawer first.
 */
export function useOpenExtensionPage(): (key: PanelKey) => void {
  const { setRoute } = useWorkbenchRoute()
  const { isOpen, toggle } = useSidebarContext()
  const isMobile = useIsMobile()
  return useCallback(
    (key: PanelKey) => {
      // On a phone the sidebar is a drawer over the page: close it on the
      // way out, as the built-in rows do. From the status bar it is
      // already closed, and a toggle would open it.
      if (isMobile && isOpen) toggle()
      useExtensionsStore.getState().openPage(key)
      setRoute("extension")
    },
    [isMobile, isOpen, toggle, setRoute]
  )
}

/** The extension page on screen: the target while the `extension` route
 *  shows, else `null`. Marks its sidebar row. */
export function useShownExtensionPage(): PanelKey | null {
  const { routeId } = useWorkbenchRoute()
  const target = useExtensionsStore((state) => state.pageTarget)
  return routeId === "extension" ? target : null
}

/** What the sidebar draws one row from. */
export interface ExtensionSidebarNavRowProps {
  row: ExtensionNavRow
  /** This row's page is on screen. */
  active: boolean
  /** Open its page (closing the mobile drawer first). */
  onOpen: () => void
}

export interface ExtensionSidebarNavRowsProps {
  /** The sidebar's nav item visibility; a row the user hid is left out. */
  visibility: SidebarNavItemVisibility
  /** Draws one row with the sidebar's own button. */
  renderRow: (props: ExtensionSidebarNavRowProps) => ReactNode
}

/**
 * The sidebar's extension rows, after the built-in ones. Nothing while the
 * switch is off or no extension has a row; the page and route hooks only
 * run when there are rows.
 */
export function ExtensionSidebarNavRows({
  visibility,
  renderRow,
}: ExtensionSidebarNavRowsProps) {
  const rows = useExtensionNavRows()
  if (rows.length === 0) return null
  return (
    <SidebarNavRows rows={rows} visibility={visibility} renderRow={renderRow} />
  )
}

function SidebarNavRows({
  rows,
  visibility,
  renderRow,
}: ExtensionSidebarNavRowsProps & { rows: readonly ExtensionNavRow[] }) {
  const open = useOpenExtensionPage()
  const shown = useShownExtensionPage()
  return (
    <>
      {rows.map((row) =>
        isExtensionNavItemVisible(visibility, row.key) ? (
          <Fragment key={row.key}>
            {renderRow({
              row,
              active: shown === row.key,
              onOpen: () => open(row.key),
            })}
          </Fragment>
        ) : null
      )}
    </>
  )
}

export interface ExtensionNavBadgeProps {
  count: number
  tone: NavBadgeTone
  className?: string
}

/** The sidebar's count chip, without its tint (the page header actions'
 *  badge uses it too). */
export const NAV_BADGE_CLASS =
  "inline-flex h-[0.9375rem] min-w-[0.9375rem] shrink-0 items-center justify-center rounded-full px-1 font-mono text-[0.625rem] font-medium leading-none"

/** `attention`: the To-dos count's primary tint; `error`: the Automations
 *  failures' red. */
export const NAV_BADGE_TONE_CLASS: Record<NavBadgeTone, string> = {
  attention: "bg-primary/10 text-primary",
  error: "bg-destructive/15 text-destructive",
}

/** The row-end count: primary tint for `attention`, red for `error`, with
 *  the full sentence for screen readers. Nothing for 0. */
export function ExtensionNavBadge({
  count,
  tone,
  className,
}: ExtensionNavBadgeProps) {
  if (count <= 0) return null
  return <NavBadgeChip count={count} tone={tone} className={className} />
}

function NavBadgeChip({ count, tone, className }: ExtensionNavBadgeProps) {
  const t = useTranslations("extensions.U3")
  // A bare number says nothing about what it counts: the sentence is the
  // tooltip and what assistive tech reads in place of the digits.
  const label =
    tone === "error"
      ? t("badge.error", { count })
      : t("badge.attention", { count })
  return (
    <span
      title={label}
      data-tone={tone}
      className={cn(NAV_BADGE_CLASS, NAV_BADGE_TONE_CLASS[tone], className)}
    >
      <span aria-hidden="true">{count}</span>
      <span className="sr-only">{label}</span>
    </span>
  )
}

/**
 * The rows in the status bar's quick actions menu, after the built-in pages
 * (plan §8.2): same badge, same grey extension name; a row hidden in the
 * sidebar is still here. Not marked as current: that menu is a launcher.
 */
export function ExtensionQuickActionRows() {
  const rows = useExtensionNavRows()
  if (rows.length === 0) return null
  return <QuickActionRows rows={rows} />
}

// The hooks that need the workspace shell (route, sidebar) live below the
// empty check, so a menu rendered without extensions needs none of it.
function QuickActionRows({ rows }: { rows: readonly ExtensionNavRow[] }) {
  const open = useOpenExtensionPage()
  return (
    <>
      {rows.map((row) => (
        <MenuRow
          key={row.key}
          data-extension-nav-row={row.key}
          icon={
            <ExtensionIcon
              icon={row.icon}
              extension={row.extension}
              fallback={Puzzle}
              className={MENU_ICON}
            />
          }
          label={
            row.hint ? (
              <LabelWithHint label={row.title} hint={row.hint} />
            ) : (
              row.title
            )
          }
          trailing={
            row.badge ? (
              <ExtensionNavBadge
                count={row.badge.count}
                tone={row.badge.tone}
              />
            ) : null
          }
          onSelect={() => open(row.key)}
        />
      ))}
    </>
  )
}

export interface ExtensionNavVisibilityItemsProps {
  visibility: SidebarNavItemVisibility
  onChange: (key: ExtensionNavItemKey, visible: boolean) => void
}

/**
 * The extension rows' switches in the sidebar's "Display options › Menu
 * navigation items" (plan §8.2): under a divider and an "Extensions"
 * heading, one per row, the extension name on the right (left out when it
 * equals the title). Nothing when no extension has a row.
 */
export function ExtensionNavVisibilityItems({
  visibility,
  onChange,
}: ExtensionNavVisibilityItemsProps) {
  const rows = useExtensionNavRows()
  const t = useTranslations("extensions.U3")
  if (rows.length === 0) return null
  return (
    <>
      <DropdownMenuSeparator />
      <DropdownMenuLabel>{t("nav.group")}</DropdownMenuLabel>
      {rows.map((row) => {
        const key = row.key
        if (!isExtensionNavItemKey(key)) return null
        return (
          <DropdownMenuCheckboxItem
            key={key}
            checked={isNavItemVisible(visibility, key)}
            onCheckedChange={(value) => onChange(key, value)}
            // A settings panel: choosing keeps it open.
            onSelect={(event) => event.preventDefault()}
          >
            <ExtensionIcon
              icon={row.icon}
              extension={row.extension}
              fallback={Puzzle}
              className="size-4 text-muted-foreground"
            />
            <span className="min-w-0 truncate">{row.title}</span>
            {row.hint ? (
              <span className="ms-auto shrink-0 ps-3 text-xs text-muted-foreground">
                {row.hint}
              </span>
            ) : null}
          </DropdownMenuCheckboxItem>
        )
      })}
    </>
  )
}
