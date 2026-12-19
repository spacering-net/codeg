"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { SquareTerminal, X } from "lucide-react"
import { useTranslations } from "next-intl"

import { AuxPanel, type AuxPanelExtraTab } from "@/components/layout/aux-panel"
import { TerminalPanel } from "@/components/terminal/terminal-panel"
import {
  Drawer,
  DrawerContent,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { isAuxTabKey, type AuxTabKey } from "@/lib/aux-panel-tab-order"
import { cn } from "@/lib/utils"

import {
  MOBILE_HEADER_ROW,
  MOBILE_HEADER_TITLE_START,
  MOBILE_ICON,
  MOBILE_ICON_BUTTON,
} from "../mobile-metrics"
import { MobileTerminalControl } from "./mobile-terminal-control"

const TERMINAL_TAB = "mobile-terminal"
const STORAGE_KEY = "codeg:mobile-files-tab"
const FIRST_TAB: AuxTabKey = "session_details"

type DrawerTab = AuxTabKey | typeof TERMINAL_TAB

/** The tab it last showed, across openings and visits: the session details
 *  until one is picked. */
function loadTab(): DrawerTab {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY)
    return raw === TERMINAL_TAB || isAuxTabKey(raw) ? raw : FIRST_TAB
  } catch {
    return FIRST_TAB
  }
}

function saveTab(tab: DrawerTab): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, tab)
  } catch {
    // Not remembered: it opens on the session details next time.
  }
}

/**
 * A conversation's — or a draft's — "files & changes" on the phone: the aux
 * panel itself (session details, files, changes, commits, the project's
 * tasks, automations, issues and pull requests, an extension's panels) in its
 * phone layout, a row of tabs over the selected one, with the conversation's
 * terminal as one more tab at the end; in a drawer from the side, titled with
 * the tab shown. The panel reads the active tab and folder, which the
 * conversation host has already made this conversation's.
 *
 * It opens on the tab picked last time it was open — in any conversation —
 * the session details at first; one this conversation does not have (the
 * terminal with no working directory, a tab since hidden) shows the session
 * details without forgetting the one picked: only a tab picked is
 * remembered.
 *
 * While the drawer is open the panel is held open; closing it puts the panel
 * back as it was. What closes the panel from inside — a tap on the selected
 * tab, the file tree opening a file in the viewer — closes the drawer, so the
 * file shows. Back (the gesture) closes it too.
 */
export function MobileFilesDrawer({
  open,
  onOpenChange,
  workingDir,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** The terminal's directory; none (a chat), no terminal tab. */
  workingDir: string | null
}) {
  const t = useTranslations("Mobile")
  const { isOpen, activeTab, setOpen, setActiveTab } = useAuxPanelContext()
  const [terminalSelected, setTerminalSelected] = useState(false)
  // Mounted from the first time the terminal is asked for: until then
  // nothing here reads the terminals.
  const [terminalMounted, setTerminalMounted] = useState(false)
  if (open && terminalSelected && workingDir && !terminalMounted)
    setTerminalMounted(true)

  const latest = useRef({ isOpen, activeTab, onOpenChange, workingDir })
  useEffect(() => {
    latest.current = { isOpen, activeTab, onOpenChange, workingDir }
  })

  // Open: the panel held open on the remembered tab; closed: put back as it
  // was.
  useEffect(() => {
    if (!open) return
    const before = {
      isOpen: latest.current.isOpen,
      activeTab: latest.current.activeTab,
    }
    const want = loadTab()
    setTerminalSelected(
      want === TERMINAL_TAB && latest.current.workingDir != null
    )
    setActiveTab(want === TERMINAL_TAB ? FIRST_TAB : want)
    setOpen(true)
    return () => {
      setActiveTab(before.activeTab)
      setOpen(before.isOpen)
    }
  }, [open, setActiveTab, setOpen])

  const onTabPicked = useCallback((key: string) => {
    if (key === TERMINAL_TAB || isAuxTabKey(key)) saveTab(key)
  }, [])

  // The panel closed from inside (once it has been open in the drawer):
  // the drawer goes with it.
  const shownOpen = useRef(false)
  useEffect(() => {
    if (!open) {
      shownOpen.current = false
      return
    }
    if (isOpen) {
      shownOpen.current = true
      return
    }
    if (shownOpen.current) latest.current.onOpenChange(false)
  }, [open, isOpen])

  useHistoryBackDismiss(open, () => onOpenChange(false))

  const terminalLabel = t("conversation.terminal")
  const extraTab: AuxPanelExtraTab | undefined = workingDir
    ? {
        key: TERMINAL_TAB,
        label: terminalLabel,
        icon: <SquareTerminal className="size-4" />,
        content: (
          <div className="h-full min-h-0 overflow-hidden">
            <TerminalPanel />
          </div>
        ),
        selected: terminalSelected,
        onSelectedChange: setTerminalSelected,
      }
    : undefined

  return (
    <>
      <Drawer
        open={open}
        onOpenChange={onOpenChange}
        swipeDirection="right"
        disablePointerDismissal={false}
      >
        <DrawerContent
          showCloseButton={false}
          className={cn(
            SIDE_PANEL_CONTENT_CLASS,
            "pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]"
          )}
        >
          {open ? (
            <AuxPanel
              phoneLayout
              extraTab={extraTab}
              onTabPicked={onTabPicked}
              renderHeader={(title) => (
                // A phone header's measure (`mobile-metrics`): the title on
                // the 1rem gutter, the ✕ the row's round button — as the
                // tabs under it and the content (`AuxPanel`'s phone layout).
                <div
                  className={cn(
                    "flex shrink-0 items-center gap-1",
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
                    onClick={() => onOpenChange(false)}
                    className={MOBILE_ICON_BUTTON}
                  >
                    <X className={MOBILE_ICON} aria-hidden />
                  </button>
                </div>
              )}
            />
          ) : (
            <DrawerTitle className="sr-only">{t("files.title")}</DrawerTitle>
          )}
        </DrawerContent>
      </Drawer>
      {terminalMounted && workingDir ? (
        <MobileTerminalControl
          workingDir={workingDir}
          open={open && terminalSelected}
        />
      ) : null}
    </>
  )
}
