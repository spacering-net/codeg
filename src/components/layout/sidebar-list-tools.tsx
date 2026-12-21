"use client"

import type { ReactNode } from "react"
import {
  Crosshair,
  Eye,
  ListChevronsDownUp,
  ListChevronsUpDown,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"

export interface SidebarListToolsProps {
  /** Scroll the list to the conversation on screen. */
  onLocate: () => void
  /** Whether every section is open, which decides what the toggle offers. */
  allExpanded: boolean
  onToggleExpandAll: () => void
  /** Controlled so a row inside (the tag filter's "Manage tags…") can close
   *  the menu on its way out. */
  viewOptionsOpen: boolean
  onViewOptionsOpenChange: (open: boolean) => void
  /** The view-options menu's rows. They belong to the sidebar's state, so the
   *  sidebar builds them and this only hosts them. */
  viewOptions: ReactNode
}

/**
 * The three tools that act on the whole conversation list rather than on one
 * section: locate the open conversation, expand / collapse every section, and
 * the view-options menu. The sidebar's header hosts it, on desktop and in the
 * narrow drawer alike.
 */
export function SidebarListTools({
  onLocate,
  allExpanded,
  onToggleExpandAll,
  viewOptionsOpen,
  onViewOptionsOpenChange,
  viewOptions,
}: SidebarListToolsProps) {
  const t = useTranslations("Folder.sidebar")
  // General umbrella name for the eye menu (tag filter + list toggles + nav
  // rows + sort + section order). Kept generic so the accessible name / tooltip
  // stays accurate as the menu gains options.
  const viewOptionsLabel = t("viewOptions")
  const toggleExpandLabel = allExpanded
    ? t("collapseAllGroups")
    : t("expandAllGroups")
  return (
    <div className="flex items-center gap-0.5">
      {/* The sidebar is unmounted while collapsed, so the list behind
          `onLocate` is live whenever this button is visible. */}
      <Button
        variant="ghost"
        size="icon"
        className="h-6 w-6 shrink-0 text-muted-foreground"
        onClick={onLocate}
        title={t("locateActiveConversation")}
        aria-label={t("locateActiveConversation")}
      >
        <Crosshair aria-hidden="true" className="h-3.5 w-3.5" />
      </Button>
      {/* An icon button rather than a row of the view-options menu: it acts on
          the list right now instead of storing a display preference, and it
          took two clicks there. The icon states the direction, hence
          label-free with a tooltip. */}
      <Button
        variant="ghost"
        size="icon"
        className="h-6 w-6 shrink-0 text-muted-foreground"
        onClick={onToggleExpandAll}
        title={toggleExpandLabel}
        aria-label={toggleExpandLabel}
      >
        {allExpanded ? (
          <ListChevronsDownUp aria-hidden="true" className="h-3.5 w-3.5" />
        ) : (
          <ListChevronsUpDown aria-hidden="true" className="h-3.5 w-3.5" />
        )}
      </Button>
      <DropdownMenu
        open={viewOptionsOpen}
        onOpenChange={onViewOptionsOpenChange}
      >
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            className="h-6 w-6 shrink-0 text-muted-foreground"
            title={viewOptionsLabel}
            aria-label={viewOptionsLabel}
          >
            {/* An eye, not a funnel: the menu as a whole decides what the
                list shows and in what order. Its one filter, by tags, wears
                the funnel on its own row, and a filter that is on announces
                itself in the strip above the list. */}
            <Eye aria-hidden="true" className="h-3.5 w-3.5" />
          </Button>
        </DropdownMenuTrigger>
        {/* Wider than the shared `min-w-48`: the section-order rows carry a
            position chip and two move buttons beside the name, and the menu
            clips overflow-x — 48 would start truncating longer localized
            section names. */}
        <DropdownMenuContent align="end" className="min-w-56">
          {viewOptions}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  )
}
