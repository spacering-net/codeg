"use client"

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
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
 * terminal as one more tab at the end; in a drawer (on the phone a sheet from
 * the bottom, see `Drawer`), titled with the tab shown. The panel reads the
 * active tab and folder, which the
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
  useHistoryBackDismiss(open, () => onOpenChange(false))
  const close = useCallback(() => onOpenChange(false), [onOpenChange])
  return (
    <Drawer
      open={open}
      onOpenChange={onOpenChange}
      swipeDirection="right"
      disablePointerDismissal={false}
    >
      {/* On the phone the drawer is a sheet from the bottom, as tall as the
          screen allows (see `Drawer`). The sheet takes the panel's colour
          (`AuxPanel` paints `bg-sidebar` on the phone), so its grabber strip
          and the safe area under the panel aren't bands of another one. */}
      <DrawerContent
        showCloseButton={false}
        className={cn(SIDE_PANEL_CONTENT_CLASS, "bg-sidebar")}
      >
        {open ? (
          <MobileFilesPanel
            workingDir={workingDir}
            onClose={close}
            onClosedInside={close}
            renderTitle={(title, className) => (
              <DrawerTitle className={className}>{title}</DrawerTitle>
            )}
          />
        ) : (
          <DrawerTitle className="sr-only">{t("files.title")}</DrawerTitle>
        )}
      </DrawerContent>
    </Drawer>
  )
}

/**
 * "Files & changes" pinned beside a conversation with the room for it (a
 * tablet): the drawer's panel as a column of its own, kept while the
 * conversations on screen change — it follows the active one. Opening it
 * shows the session details rather than a terminal picked last: a terminal
 * is started (and takes the focus) only when its tab is picked here.
 */
export function MobileFilesColumn({
  workingDir,
  onClose,
}: {
  workingDir: string | null
  /** Its ✕: unpinned. */
  onClose: () => void
}) {
  const { setOpen } = useAuxPanelContext()
  // A tap on the selected tab, a file opened from the tree, closes the
  // panel; pinned, it stays (the file viewer covers the screen for the
  // file).
  const reopen = useCallback(() => setOpen(true), [setOpen])
  return (
    <aside className="flex w-[21rem] shrink-0 flex-col border-s border-border/60">
      <MobileFilesPanel
        workingDir={workingDir}
        onClose={onClose}
        onClosedInside={reopen}
        pinned
        renderTitle={(title, className) => (
          <h2 className={className}>{title}</h2>
        )}
      />
    </aside>
  )
}

/** The panel, held open on the remembered tab while mounted and put back
 *  as it was after; titled by what holds it (a drawer's title must be the
 *  drawer's own). */
function MobileFilesPanel({
  workingDir,
  onClose,
  onClosedInside,
  renderTitle,
  pinned = false,
}: {
  workingDir: string | null
  onClose: () => void
  /** The panel closed from inside, once it has been open. */
  onClosedInside: () => void
  renderTitle: (title: string, className: string) => ReactNode
  /** Opened by itself, beside the conversation: not on the terminal. */
  pinned?: boolean
}) {
  const t = useTranslations("Mobile")
  const { isOpen, activeTab, setOpen, setActiveTab } = useAuxPanelContext()
  const [terminalSelected, setTerminalSelected] = useState(false)
  // Mounted from the first time the terminal is asked for: until then
  // nothing here reads the terminals.
  const [terminalMounted, setTerminalMounted] = useState(false)
  if (terminalSelected && workingDir && !terminalMounted)
    setTerminalMounted(true)

  const latest = useRef({ isOpen, activeTab, onClosedInside, workingDir })
  useEffect(() => {
    latest.current = { isOpen, activeTab, onClosedInside, workingDir }
  })

  // Shown: the panel held open on the remembered tab; gone: put back as it
  // was.
  useEffect(() => {
    const before = {
      isOpen: latest.current.isOpen,
      activeTab: latest.current.activeTab,
    }
    const want = loadTab()
    setTerminalSelected(
      !pinned && want === TERMINAL_TAB && latest.current.workingDir != null
    )
    setActiveTab(want === TERMINAL_TAB ? FIRST_TAB : want)
    setOpen(true)
    return () => {
      setActiveTab(before.activeTab)
      setOpen(before.isOpen)
    }
    // Once, for as long as it is shown.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [setActiveTab, setOpen])

  const onTabPicked = useCallback((key: string) => {
    if (key === TERMINAL_TAB || isAuxTabKey(key)) saveTab(key)
  }, [])

  // The panel closed from inside (once it has been open here).
  const shownOpen = useRef(false)
  useEffect(() => {
    if (isOpen) {
      shownOpen.current = true
      return
    }
    if (shownOpen.current) {
      shownOpen.current = false
      latest.current.onClosedInside()
    }
  }, [isOpen])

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
      <AuxPanel
        phoneLayout
        extraTab={extraTab}
        onTabPicked={onTabPicked}
        renderHeader={(title) => (
          // A phone header's measure (`mobile-metrics`): the title on the
          // 1rem gutter, the ✕ the row's round button — as the tabs under
          // it and the content (`AuxPanel`'s phone layout).
          <div
            className={cn(
              "flex shrink-0 items-center gap-1",
              MOBILE_HEADER_ROW
            )}
          >
            {renderTitle(
              title,
              cn(
                "min-w-0 flex-1 truncate text-base font-semibold",
                MOBILE_HEADER_TITLE_START
              )
            )}
            <button
              type="button"
              aria-label={t("files.close")}
              onClick={onClose}
              className={MOBILE_ICON_BUTTON}
            >
              <X className={MOBILE_ICON} aria-hidden />
            </button>
          </div>
        )}
      />
      {terminalMounted && workingDir ? (
        <MobileTerminalControl
          workingDir={workingDir}
          open={terminalSelected}
        />
      ) : null}
    </>
  )
}
