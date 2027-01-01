"use client"

import { useCallback, useEffect, useMemo, useRef } from "react"
import { SquareTerminal, X } from "lucide-react"
import { useTranslations } from "next-intl"

import { TerminalPanel } from "@/components/terminal/terminal-panel"
import {
  Drawer,
  DrawerContent,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import { useOptionalTerminalContext } from "@/contexts/terminal-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { resolveMobileTerminalTarget } from "@/lib/mobile-terminal-target"
import { cn } from "@/lib/utils"

import {
  MOBILE_HEADER_ROW,
  MOBILE_HEADER_TITLE_START,
  MOBILE_ICON,
  MOBILE_ICON_BUTTON,
} from "./mobile-metrics"

export function useMobileTerminalActions() {
  const terminal = useOptionalTerminalContext()
  const latestRef = useRef(terminal)
  useEffect(() => {
    latestRef.current = terminal
  })
  const openingRef = useRef(false)

  const isOpen = terminal?.isOpen ?? false
  const liveCount = useMemo(
    () =>
      terminal
        ? terminal.tabs.filter((tab) => !terminal.exitedTerminals.has(tab.id))
            .length
        : 0,
    [terminal]
  )

  const closeTerminalDrawer = useCallback(() => {
    latestRef.current?.setOpen(false)
  }, [])

  const openTerminal = useCallback(
    async (preferredWorkingDir?: string | null, preferredFolderId?: number) => {
      const current = latestRef.current
      if (!current) return

      const dir = preferredWorkingDir?.trim() || null
      if (dir) {
        // The one shown last, if it is there; else the first that is.
        const there = current.tabs.filter((tab) => tab.workingDir === dir)
        const existing =
          there.find((tab) => tab.id === current.activeTabId) ?? there[0]
        if (existing) {
          current.switchTerminal(existing.id)
          current.setOpen(true)
          return
        }
        await current.createTerminalInDirectory(
          dir,
          undefined,
          undefined,
          preferredFolderId
        )
        return
      }

      if (current.tabs.length > 0) {
        current.setOpen(true)
        return
      }

      if (openingRef.current) return
      openingRef.current = true
      try {
        const target = await resolveMobileTerminalTarget()
        const after = latestRef.current
        if (!after || !target) return
        if (after.tabs.length > 0) {
          after.setOpen(true)
          return
        }
        await after.createTerminalInDirectory(
          target.workingDir,
          undefined,
          undefined,
          target.folderId
        )
      } finally {
        openingRef.current = false
      }
    },
    []
  )

  const toggleTerminalDrawer = useCallback(() => {
    const current = latestRef.current
    if (!current) return
    if (current.isOpen) {
      current.setOpen(false)
      return
    }
    void openTerminal()
  }, [openTerminal])

  return {
    available: terminal !== null,
    isOpen,
    liveCount,
    openTerminal,
    closeTerminalDrawer,
    toggleTerminalDrawer,
  }
}

export function MobileTerminalButton({
  className,
  iconClassName,
  workingDir,
  folderId,
}: {
  className?: string
  iconClassName?: string
  workingDir?: string | null
  folderId?: number
}) {
  const t = useTranslations("Mobile")
  const { isOpen, liveCount, openTerminal } = useMobileTerminalActions()
  const label = t("conversation.terminal")
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      aria-expanded={isOpen}
      data-mobile-terminal-trigger=""
      onClick={() => void openTerminal(workingDir, folderId)}
      className={cn(MOBILE_ICON_BUTTON, className)}
    >
      <SquareTerminal className={cn(MOBILE_ICON, iconClassName)} aria-hidden />
      {liveCount > 0 ? (
        <span
          aria-hidden
          data-mobile-terminal-active=""
          className="absolute end-2 top-2 size-[0.4375rem] rounded-full bg-primary"
        />
      ) : null}
    </button>
  )
}

/**
 * Top-level phone terminal bottom sheet, portaled directly to `document.body`
 * (outside `--kb-inset` layers so `TerminalView`'s own `kbdLift` never
 * double-subtracts the on-screen keyboard). Closing the sheet hides the view
 * while leaving every backend PTY alive for instant snapshot re-attach.
 */
export function MobileTerminalDrawer() {
  const t = useTranslations("Mobile")
  const terminal = useOptionalTerminalContext()
  const isOpen = terminal?.isOpen ?? false
  const setOpen = terminal?.setOpen
  const close = useCallback(() => {
    setOpen?.(false)
  }, [setOpen])
  useHistoryBackDismiss(isOpen, close)

  if (!terminal) return null
  const title = t("conversation.terminal")

  return (
    <Drawer
      open={isOpen}
      onOpenChange={(next) => {
        if (!next) close()
      }}
      swipeDirection="right"
      disablePointerDismissal={false}
    >
      <DrawerContent
        showCloseButton={false}
        data-mobile-terminal-drawer=""
        className={cn(SIDE_PANEL_CONTENT_CLASS, "bg-sidebar")}
      >
        {isOpen ? (
          <>
            <div
              className={cn(
                "flex shrink-0 items-center gap-1 border-b border-border/50",
                MOBILE_HEADER_ROW
              )}
            >
              <DrawerTitle
                className={cn(
                  "min-w-0 flex-1 truncate text-base font-semibold",
                  MOBILE_HEADER_TITLE_START
                )}
              >
                {title}
              </DrawerTitle>
              <button
                type="button"
                aria-label={t("files.close")}
                onClick={close}
                className={MOBILE_ICON_BUTTON}
              >
                <X className={MOBILE_ICON} aria-hidden />
              </button>
            </div>
            <div className="min-h-0 flex-1 overflow-hidden">
              <TerminalPanel />
            </div>
          </>
        ) : (
          <DrawerTitle className="sr-only">{title}</DrawerTitle>
        )}
      </DrawerContent>
    </Drawer>
  )
}
