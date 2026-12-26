"use client"

import type { ReactNode } from "react"
import { Copy } from "lucide-react"

import { Button } from "@/components/ui/button"

/**
 * Splits a path into its directory (with the separator) and its file name.
 * Either separator: the backend may run on another system than this window.
 */
export function splitPath(path: string): { dir: string; name: string } {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"))
  return { dir: path.slice(0, cut + 1), name: path.slice(cut + 1) }
}

/** A file's path on one line: a long one gives up its directory, never the
 *  name that says which file it is. */
export function FilePath({
  path,
  copyLabel,
  onCopy,
  actions,
}: {
  path: string
  copyLabel: string
  onCopy: () => void
  /** More buttons after "copy". */
  actions?: ReactNode
}) {
  const { dir, name } = splitPath(path)
  return (
    <div className="flex items-center gap-1.5 rounded-md border bg-background/60 py-0.5 ps-2 pe-0.5">
      <span
        dir="ltr"
        className="flex min-w-0 flex-1 font-mono text-2xs"
        title={path}
      >
        {dir ? (
          <span className="truncate text-muted-foreground">{dir}</span>
        ) : null}
        <span className="shrink-0 text-foreground">{name}</span>
      </span>
      <Button
        type="button"
        variant="ghost"
        size="icon-xs"
        title={copyLabel}
        aria-label={copyLabel}
        onClick={onCopy}
      >
        <Copy className="size-3" aria-hidden="true" />
      </Button>
      {actions}
    </div>
  )
}
