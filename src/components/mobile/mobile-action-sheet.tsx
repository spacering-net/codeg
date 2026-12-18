"use client"

import type { ComponentType } from "react"

import {
  Drawer,
  DrawerContent,
  DrawerDescription,
  DrawerTitle,
} from "@/components/ui/drawer"
import { cn } from "@/lib/utils"

export interface MobileAction {
  key: string
  label: string
  icon?: ComponentType<{ className?: string }>
  destructive?: boolean
  onSelect: () => void
}

/**
 * A phone's list of actions on one thing, from the bottom of the screen:
 * the thing's name, then one full-width row per action. Choosing one closes
 * the sheet first, so an action that opens a dialog or pushes a screen never
 * finds the sheet still in the way. Swipe down, Escape or a press outside
 * close it without acting.
 */
export function MobileActionSheet({
  open,
  onOpenChange,
  title,
  description,
  actions,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: string
  actions: readonly MobileAction[]
}) {
  return (
    <Drawer
      open={open}
      onOpenChange={onOpenChange}
      swipeDirection="down"
      modal
      disablePointerDismissal={false}
    >
      <DrawerContent
        showCloseButton={false}
        className="max-h-[80vh] p-0 pb-[env(safe-area-inset-bottom)]"
      >
        <div className="border-b border-border/60 px-4 pt-4 pb-3">
          <DrawerTitle className="truncate text-sm font-semibold">
            {title}
          </DrawerTitle>
          {description ? (
            <DrawerDescription className="mt-0.5 line-clamp-2 text-xs text-muted-foreground">
              {description}
            </DrawerDescription>
          ) : null}
        </div>
        <ul className="py-1">
          {actions.map((action) => {
            const Icon = action.icon
            return (
              <li key={action.key}>
                <button
                  type="button"
                  onClick={() => {
                    onOpenChange(false)
                    action.onSelect()
                  }}
                  className={cn(
                    "flex h-12 w-full items-center gap-3 px-4 text-start text-sm active:bg-muted",
                    action.destructive && "text-destructive"
                  )}
                >
                  {Icon ? (
                    <Icon className="size-[1.125rem] shrink-0" aria-hidden />
                  ) : null}
                  <span className="min-w-0 flex-1 truncate">
                    {action.label}
                  </span>
                </button>
              </li>
            )
          })}
        </ul>
      </DrawerContent>
    </Drawer>
  )
}
