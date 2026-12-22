import type { ComponentProps } from "react"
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
