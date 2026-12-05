"use client"

/**
 * The right-click of a file a message on the assistants page links: the
 * output tab's document menu (`FileMenuItems`) — open it here, with its
 * default app, in the file manager or VS Code; copy its paths or the file
 * itself; download it where it lives on another machine — in place of the
 * transcript's plain one. Put in place for the page through
 * `FileReferenceMenuContext`, which resolves the path the way a click on the
 * badge does; "Open file" is that click, so it opens where the click would
 * (the drawer beside the conversation).
 */

import { useEffect, useState, type ReactNode } from "react"

import { useOpenLinkOrFile } from "@/components/ai-elements/link-safety"
import type { FileReferenceMenuProps } from "@/components/message/file-reference-actions"
import { expandHomePath, isHomeRelativePath } from "@/lib/file-open-target"

import { FileMenuItems } from "./aux-parts/output/doc-menu"
import { baseName } from "./aux-parts/output/outcome"

export function PaFileMenu({
  target,
  paths,
  downloadRoot,
}: FileReferenceMenuProps) {
  const openLinkOrFile = useOpenLinkOrFile()
  const written = paths?.absolute ?? null
  const home = written != null && isHomeRelativePath(written)
  // A `~/` path is expanded by the backend; the system's apps need the real
  // one. Until it is in (or if it never is), the file can only be opened.
  const [expanded, setExpanded] = useState<{
    from: string
    to: string
  } | null>(null)
  useEffect(() => {
    if (!home || written == null) return
    let cancelled = false
    void expandHomePath(written).then((to) => {
      if (!cancelled) setExpanded({ from: written, to })
    })
    return () => {
      cancelled = true
    }
  }, [home, written])
  const absolute = !home
    ? written
    : expanded?.from === written && !isHomeRelativePath(expanded.to)
      ? expanded.to
      : null

  return (
    <FileMenuItems
      name={baseName(absolute ?? written ?? target)}
      relativePath={paths?.relative ?? null}
      absolutePath={absolute}
      downloadRoot={downloadRoot}
      onOpen={() => void openLinkOrFile(target)}
    />
  )
}

/** What the page puts in `FileReferenceMenuContext`. */
export function renderPaFileMenu(props: FileReferenceMenuProps): ReactNode {
  return <PaFileMenu {...props} />
}
