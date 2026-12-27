"use client"

import type { ReactElement, ReactNode } from "react"
import { Slot } from "radix-ui"

import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { ScrollArea } from "@/components/ui/scroll-area"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"

interface SourcePopoverProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** What the list is of. */
  title: string
  /** What is to be said of it as it is. */
  hint?: string | null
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
  hint,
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
        sideOffset={8}
        collisionPadding={8}
        aria-label={title}
        className="max-h-(--radix-popover-content-available-height) w-88 max-w-[calc(100vw-1rem)] gap-0 overflow-hidden p-0 ring-border"
      >
        <header className="shrink-0 px-4.5 pt-3 pb-1 text-xs leading-5">
          <p className="font-medium">{title}</p>
          {hint ? <p className="text-muted-foreground">{hint}</p> : null}
        </header>
        <ScrollArea className="min-h-0 flex-1">
          <div className="p-1.5 pt-0">{children}</div>
        </ScrollArea>
      </PopoverContent>
    </Popover>
  )
}

function Sheet({
  open,
  onOpenChange,
  title,
  hint,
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
          <div className="shrink-0 px-4.5 pt-4 pb-1.5">
            <DrawerTitle className="truncate text-base font-semibold">
              {title}
            </DrawerTitle>
            {hint ? (
              <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
            ) : null}
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5 pt-0">
            {children}
          </div>
        </DrawerContent>
      </Drawer>
    </>
  )
}

/** Between the list and what else can be done. */
export function SourcePopoverRule() {
  return <div aria-hidden className="mx-3 my-1.5 h-px bg-border" />
}
