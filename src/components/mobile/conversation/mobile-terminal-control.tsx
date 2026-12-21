"use client"

import { useEffect, useRef } from "react"

import { useTerminalContext } from "@/contexts/terminal-context"

/**
 * A conversation's terminal on the phone — the "terminal" tab of its "files &
 * changes" drawer: while `open`, the workspace's terminal panel is open on a
 * terminal in the conversation's working directory (the one already open
 * there, or a new one). Renders nothing; the drawer shows the panel.
 *
 * Whether the panel is open is the drawer's to say only while it is: the
 * panel's stored open state (which the desktop layout keeps, and restores) is
 * put back to closed after only if this is what opened it — a panel already
 * open before stays open after.
 */
export function MobileTerminalControl({
  workingDir,
  open,
}: {
  workingDir: string
  open: boolean
}) {
  const { isOpen, tabs, toggle, switchTerminal, createTerminalInDirectory } =
    useTerminalContext()
  const latest = useRef({ isOpen, tabs, toggle, switchTerminal })
  useEffect(() => {
    latest.current = { isOpen, tabs, toggle, switchTerminal }
  })

  // Whether this is what opened the panel (and so must close it).
  const opened = useRef(false)

  useEffect(() => {
    if (!open) return
    const now = latest.current
    // Both paths below leave the panel open (a new terminal opens it too).
    // Kept once set: a re-run while open (another directory) sees the panel
    // this opened as open.
    opened.current ||= !now.isOpen
    const there = now.tabs.find((tab) => tab.workingDir === workingDir)
    if (there) {
      now.switchTerminal(there.id)
      if (!now.isOpen) now.toggle()
    } else {
      void createTerminalInDirectory(workingDir)
    }
  }, [open, workingDir, createTerminalInDirectory])

  // Closed here — or gone, with the drawer or the pinned column holding
  // it: closed for the panel too.
  useEffect(() => {
    if (open || !opened.current) return
    opened.current = false
    if (latest.current.isOpen) latest.current.toggle()
  }, [open])
  useEffect(
    () => () => {
      if (!opened.current) return
      opened.current = false
      if (latest.current.isOpen) latest.current.toggle()
    },
    []
  )

  return null
}
