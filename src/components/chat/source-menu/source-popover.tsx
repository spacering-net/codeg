"use client"

import type { ReactElement, ReactNode } from "react"
import { Slot } from "radix-ui"

import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"

interface SourcePopoverProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** What the list is of; the title of the phone's sheet. */
  title: string
  /** The button it opens from. */
  trigger: ReactElement
  align?: "start" | "center" | "end"
  /** Mounted only while it is open. */
  children: ReactNode
}

/** Where a list of sources opens: over its button on the desktop, as a sheet
 *  from the bottom on the phone. */
export function SourcePopover(props: SourcePopoverProps) {
  return useMobileUi() ? <Sheet {...props} /> : <Panel {...props} />
}

function Panel({
  open,
  onOpenChange,
  title,
  trigger,
  align = "end",
  children,
}: SourcePopoverProps) {
  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger asChild>{trigger}</PopoverTrigger>
      <PopoverContent
        side="top"
        align={align}
        collisionPadding={8}
        aria-label={title}
        className="max-h-(--radix-popover-content-available-height) w-[23rem] max-w-[calc(100vw-1rem)] gap-0 overflow-y-auto overscroll-contain p-1.5"
      >
        {children}
      </PopoverContent>
    </Popover>
  )
}

function Sheet({
  open,
  onOpenChange,
  title,
  trigger,
  children,
}: SourcePopoverProps) {
  useHistoryBackDismiss(open, () => onOpenChange(false))
  return (
    <>
      <Slot.Root
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => onOpenChange(true)}
      >
        {trigger}
      </Slot.Root>
      <Drawer
        open={open}
        onOpenChange={onOpenChange}
        swipeDirection="down"
        modal
        disablePointerDismissal={false}
      >
        <DrawerContent
          showCloseButton={false}
          className="max-h-[80vh] p-0 pb-[var(--safe-bottom)] md:mx-auto md:max-w-lg"
        >
          <div className="shrink-0 border-b border-border/60 px-4 pt-4 pb-3">
            <DrawerTitle className="truncate text-base font-semibold">
              {title}
            </DrawerTitle>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5">
            {children}
          </div>
        </DrawerContent>
      </Drawer>
    </>
  )
}
