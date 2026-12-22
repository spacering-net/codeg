"use client"

import { createContext, useContext, type ReactNode } from "react"
import { ChevronRight, MessagesSquare } from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { IslandTab, IslandTabStrip } from "@/components/layout/island-tab"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { cn } from "@/lib/utils"

interface WorkbenchPageTitleProps {
  title: string
  /**
   * For a route with a second level (the canvas list → one canvas), while the
   * second level is showing: the title turns into the way back up to the
   * route's own top level, and `trail` names where the user is now.
   */
  onTitleClick?: () => void
  /** Accessible name / tooltip for the title when it is a way back. */
  titleActionLabel?: string
  /** Further breadcrumb segments after the title. */
  trail?: ReactNode
  /** Who the page is, drawn just before its title: the personal agent's
   *  avatar. Not a route glyph (see below). With an empty `title`, it is
   *  the title (the assistants page's capsule of face and name). */
  leading?: ReactNode
  /** For a route whose trail can outgrow the strip (Harness's section tabs):
   *  `shrink`, so the trail gives way rather than the window's drag area. */
  className?: string
}

const WorkbenchTitleBackContext = createContext(true)
const WorkbenchTitleTabContext = createContext(false)

/**
 * Draws the titles below as a tab seated on the page's island (the desktop
 * workspace's islands — `WorkspaceContent`), like the conversation and file
 * tabs: the way back to the conversations is the tab's ×. Wraps the page too,
 * so a route can move what its title carried beside it (Harness's section
 * tabs) into the island while its title is a tab.
 */
export function WorkbenchTitleAsTab({ children }: { children: ReactNode }) {
  return (
    <WorkbenchTitleTabContext.Provider value={true}>
      {children}
    </WorkbenchTitleTabContext.Provider>
  )
}

/** Whether the route's title is a tab on its island (`WorkbenchTitleAsTab`). */
export function useWorkbenchTitleAsTab(): boolean {
  return useContext(WorkbenchTitleTabContext)
}

/**
 * Leaves the titles below without their way back to the conversations (the
 * breadcrumb's leading button): for a host with its own back — the phone's
 * screens, where "back" is the stack's (plan seam S7).
 */
export function WorkbenchTitleBackHidden({
  children,
}: {
  children: ReactNode
}) {
  return (
    <WorkbenchTitleBackContext.Provider value={false}>
      {children}
    </WorkbenchTitleBackContext.Provider>
  )
}

/**
 * Shared header for every full-page workbench route, rendered into the
 * window-chrome strip above the page (the h-10 band the fixed corner overlays
 * sit on — see `WorkbenchRouteStrip` in workbench-content.tsx).
 *
 * It reads as a breadcrumb: a conversations button, a chevron, then the route's
 * title. That leading button is the ONLY way back out of a full-page route — it
 * replaces the lone back-arrow that used to sit in the top-right chrome next to
 * the (window-level) settings gear, where nothing said it meant "leave this
 * page". Here the trail itself says it.
 *
 * No route glyph before the title: it repeated the icon on the sidebar row the
 * user just came from, and the title already names the page. A page that is
 * someone — the personal agent — puts their avatar there instead (`leading`).
 *
 * On the desktop workspace's islands (`WorkbenchTitleAsTab`) the same parts
 * make a tab seated on the page's island instead, and the way back is the
 * tab's ×, as closing a conversation or file tab is.
 */
export function WorkbenchPageTitle({
  title,
  onTitleClick,
  titleActionLabel,
  trail,
  leading,
  className,
}: WorkbenchPageTitleProps) {
  const tTitleBar = useTranslations("Folder.folderTitleBar")
  const { openConversations } = useWorkbenchRoute()
  const showBack = useContext(WorkbenchTitleBackContext)
  const asTab = useContext(WorkbenchTitleTabContext)

  if (asTab) {
    return (
      <IslandTabStrip className={className}>
        <IslandTab
          onClose={showBack ? openConversations : undefined}
          closeLabel={tTitleBar("backToConversations")}
        >
          {/* Shrinks, so a long name truncates before it pushes the trail and
              the × out of the tab. */}
          {leading ? (
            <span className="inline-flex min-w-0">{leading}</span>
          ) : null}
          {onTitleClick ? (
            <button
              type="button"
              className="min-w-0 shrink-0 truncate rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-foreground/10 hover:text-foreground"
              onClick={onTitleClick}
              title={titleActionLabel}
              aria-label={titleActionLabel}
            >
              {title}
            </button>
          ) : title ? (
            <h1 className="min-w-0 truncate">{title}</h1>
          ) : null}
          {trail}
        </IslandTab>
      </IslandTabStrip>
    )
  }

  return (
    // pl-3, not pl-4: the icon button carries its own optical padding, so the
    // breadcrumb's glyph lands on the same rail a bare pl-4 title used to.
    <div
      className={cn(
        "flex h-10 min-w-0 shrink-0 items-center gap-1",
        showBack ? "pl-3" : "pl-1",
        className
      )}
    >
      {showBack ? (
        <>
          <Button
            variant="ghost"
            size="icon"
            className="h-6 w-6 shrink-0 text-muted-foreground hover:bg-foreground/10 hover:text-foreground dark:hover:bg-foreground/10"
            onClick={openConversations}
            title={tTitleBar("backToConversations")}
            aria-label={tTitleBar("backToConversations")}
          >
            <MessagesSquare className="h-3.5 w-3.5" />
          </Button>
          <ChevronRight
            className="size-3 shrink-0 text-muted-foreground/50"
            aria-hidden="true"
          />
        </>
      ) : null}
      {leading ? (
        <span className="ms-0.5 inline-flex shrink-0">{leading}</span>
      ) : null}
      {onTitleClick ? (
        // Same rail as the heading it replaces: `px-1` puts the text where the
        // heading's `pl-1` did, so going one level down doesn't shift it.
        <button
          type="button"
          className="min-w-0 shrink-0 truncate rounded-md px-1 py-1 text-[0.8125rem] font-medium leading-none text-muted-foreground transition-colors hover:bg-foreground/10 hover:text-foreground"
          onClick={onTitleClick}
          title={titleActionLabel}
          aria-label={titleActionLabel}
        >
          {title}
        </button>
      ) : title ? (
        <h1 className="min-w-0 truncate pl-1 text-[0.8125rem] font-semibold leading-none">
          {title}
        </h1>
      ) : null}
      {trail}
    </div>
  )
}
