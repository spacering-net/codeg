import type { ComponentProps, ReactNode } from "react"
import { cn } from "@/lib/utils"

/**
 * One island of the desktop workspace: a rounded panel on the canvas (the
 * conversation, the files, the terminal, the aux panel, a full-page route).
 *
 * Its fill is the old content background (`island-bg`, globals.css), so what
 * sits inside keeps painting `bg-background` as before; its corners are
 * `--radius-xl`, which follows the radius set under Appearance. It clips its
 * content to those corners.
 */
export function Island({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-island=""
      className={cn(
        "island-bg relative flex min-h-0 min-w-0 flex-col overflow-hidden rounded-xl",
        className
      )}
      {...props}
    />
  )
}

/**
 * The header row at the top of an island: a title, what it counts or where it
 * points, and the island's own actions at the end — over a divider, like the
 * conversation and file headers.
 */
export function IslandHeader({
  title,
  count,
  context,
  actions,
  className,
}: {
  title: ReactNode
  /** A number shown after the title (open issues, changed files…). */
  count?: ReactNode
  /** What the island is about (a repository, a project), after the count. */
  context?: ReactNode
  /** Icon buttons and menus, at the end of the row. */
  actions?: ReactNode
  className?: string
}) {
  return (
    <div
      data-island-header=""
      // Narrowing, the title is the last thing to give: the context (a
      // repository, a project) shortens first, and below 20rem the count
      // drops out to leave it room.
      className={cn(
        "@container/island-header island-px flex h-10 shrink-0 items-center gap-2 border-b border-border/50",
        className
      )}
    >
      <h2 className="shrink-0 whitespace-nowrap text-[0.8125rem] leading-5 font-semibold">
        {title}
      </h2>
      {count != null ? (
        <span className="shrink-0 text-xs text-muted-foreground tabular-nums @max-[20rem]/island-header:hidden">
          {count}
        </span>
      ) : null}
      {context != null ? (
        <span className="min-w-0 truncate text-xs text-muted-foreground">
          {context}
        </span>
      ) : null}
      {actions != null ? (
        <div className="ms-auto flex shrink-0 items-center gap-0.5">
          {actions}
        </div>
      ) : null}
    </div>
  )
}
