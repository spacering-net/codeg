"use client"

import { useEffect, useRef } from "react"
import { useTranslations } from "next-intl"

import { AuxPanel } from "@/components/layout/aux-panel"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { isAuxPanelTab } from "@/lib/aux-panel-tab-order"
import { formatConversationTitle } from "@/lib/conversation-title"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

import type { MobileView } from "../mobile-location"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTopBar } from "../mobile-top-bar"

type FilesView = Extract<MobileView, { v: "files" }>

/**
 * A conversation's "files & changes" (plan §6.3): the aux panel itself —
 * session details, files, changes, commits, the project's tasks,
 * automations, issues and pull requests, an extension's panels — in its
 * phone layout (a row of tabs over the selected one). It reads the active
 * tab and folder, which the conversation host has already made this
 * conversation's. While the screen is up the panel is held open on the
 * address's tab; leaving puts the panel back as it was.
 */
export function MobileFilesScreen({ view }: { view: FilesView }) {
  const t = useTranslations("Mobile")
  const nav = useMobileNavigator()
  const { isOpen, activeTab, setOpen, setActiveTab } = useAuxPanelContext()
  const title = useAppWorkspaceStore((s) => {
    const row = s.conversations.find((c) => c.id === view.id)
    return row ? formatConversationTitle(row.title) : null
  })

  // Open on the address's tab; put the panel back on the way out.
  useEffect(() => {
    const before = { isOpen, activeTab }
    setActiveTab(view.t)
    setOpen(true)
    return () => {
      setActiveTab(before.activeTab)
      setOpen(before.isOpen)
    }
    // Once per screen: the restore must see the state from before it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // From the first render that has the panel open on the asked tab (both
  // updates above land in it together), the panel leads: its tab goes into
  // the address — the panel may also have moved off a tab this conversation
  // lacks. It is this screen, so it does not close: what closes it (a tap on
  // the selected tab, the file tree opening a file in the viewer above) is
  // undone, and leaving is ← or back.
  const ready = useRef(false)
  const asked = useRef(view.t)
  useEffect(() => {
    if (!ready.current) {
      if (!isOpen || activeTab !== asked.current) {
        // Not there yet — or closed again by the provider restoring its
        // stored state, which runs after this on a page opened right here.
        setActiveTab(asked.current)
        setOpen(true)
        return
      }
      ready.current = true
    }
    if (!isOpen) {
      setOpen(true)
      return
    }
    // An extension's tab is not kept in the address.
    if (isAuxPanelTab(activeTab) && activeTab !== view.t) {
      nav.replace({ ...view, t: activeTab })
    }
  }, [isOpen, activeTab, view, nav, setActiveTab, setOpen])

  return (
    <>
      <MobileTopBar
        title={t("files.title")}
        subtitle={title || undefined}
        onBack={nav.back}
      />
      <div className="min-h-0 flex-1">
        <AuxPanel />
      </div>
    </>
  )
}
