"use client"

import { createContext, useContext, type ReactNode } from "react"
import type { AuxTabKey } from "@/lib/aux-panel-tab-order"
import { IslandHeader } from "./island"

/**
 * The tab titles, as the rail names them — set by the desktop aux panel only.
 * There each tab opens its island with a header row of its own, holding the
 * actions the tab's toolbar holds elsewhere. In the narrow window's drawer and
 * the phone layout it is absent: the drawer names the tab itself, and the tabs
 * keep their toolbars where they always were.
 */
const AuxTabTitleContext = createContext<((tab: AuxTabKey) => string) | null>(
  null
)

export function AuxTabHeadersProvider({
  titleOf,
  children,
}: {
  titleOf: (tab: AuxTabKey) => string
  children: ReactNode
}) {
  return (
    <AuxTabTitleContext.Provider value={titleOf}>
      {children}
    </AuxTabTitleContext.Provider>
  )
}

/** Whether the tab heads itself with an island header (the desktop panel):
 *  its actions go there, rather than in its own toolbar. */
export function useAuxTabHeaders(): boolean {
  return useContext(AuxTabTitleContext) != null
}

/**
 * A tab's island header: its name, then what it counts or is about, and its
 * actions at the end. Renders nothing outside the desktop panel.
 */
export function AuxTabHeader({
  tab,
  count,
  context,
  actions,
}: {
  tab: AuxTabKey
  count?: ReactNode
  context?: ReactNode
  actions?: ReactNode
}) {
  const titleOf = useContext(AuxTabTitleContext)
  if (titleOf == null) return null
  return (
    <IslandHeader
      title={titleOf(tab)}
      count={count}
      context={context}
      actions={actions}
    />
  )
}

/**
 * A tab body under its header, for a tab that renders several bodies (loading,
 * empty, error, the list) and heads every one the same way. Outside the
 * desktop panel the body alone, exactly as before.
 */
export function AuxTabFrame({
  header,
  children,
}: {
  header: ReactNode
  children: ReactNode
}) {
  const headed = useAuxTabHeaders()
  if (!headed) return <>{children}</>
  return (
    <div className="flex h-full min-h-0 flex-col">
      {header}
      <div className="flex min-h-0 flex-1 flex-col">{children}</div>
    </div>
  )
}
