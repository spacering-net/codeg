"use client"

import { Fragment, type ReactNode } from "react"
import type { LucideIcon } from "lucide-react"

import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"

/** One thing to do with an agent, in its menu. */
export interface AgentMenuItem {
  id: string
  label: string
  icon: LucideIcon
  onSelect: () => void
  disabled?: boolean
  destructive?: boolean
  /** A line above it. */
  apart?: boolean
}

/** The items under the button `children`. */
export function AgentMenu({
  items,
  children,
}: {
  items: readonly AgentMenuItem[]
  children: ReactNode
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>{children}</DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-48">
        {items.map(({ icon: Icon, ...item }) => (
          <Fragment key={item.id}>
            {item.apart ? <DropdownMenuSeparator /> : null}
            <DropdownMenuItem
              variant={item.destructive ? "destructive" : "default"}
              disabled={item.disabled}
              onSelect={item.onSelect}
            >
              <Icon aria-hidden />
              {item.label}
            </DropdownMenuItem>
          </Fragment>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The same items on a right click (or a long press) on `children`. */
export function AgentContextMenu({
  items,
  children,
}: {
  items: readonly AgentMenuItem[]
  children: ReactNode
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <ContextMenuContent className="min-w-48">
        {items.map(({ icon: Icon, ...item }) => (
          <Fragment key={item.id}>
            {item.apart ? <ContextMenuSeparator /> : null}
            <ContextMenuItem
              variant={item.destructive ? "destructive" : "default"}
              disabled={item.disabled}
              onSelect={item.onSelect}
            >
              <Icon aria-hidden />
              {item.label}
            </ContextMenuItem>
          </Fragment>
        ))}
      </ContextMenuContent>
    </ContextMenu>
  )
}
