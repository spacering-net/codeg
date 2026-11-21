"use client"

import { useMemo } from "react"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useIsActiveChatMode } from "@/hooks/use-is-active-chat-mode"
import { useExtensionAuxTabs } from "@/components/extensions/aux-tabs"
import { useAuxTabOrder, visibleAuxTabOrder } from "@/lib/aux-panel-tab-order"
import { useAuxTabMetadata } from "./aux-panel-tab-meta"
import { AUX_RAIL_TRIGGER_CLASS } from "./aux-panel-tab-rail"
import { Island } from "./island"

export function AuxPanelCollapsedRail() {
  const { isOpen, restored, openTab } = useAuxPanelContext()
  const { activeFolderId } = useActiveFolder()
  const isChatMode = useIsActiveChatMode()
  const { isConversations } = useWorkbenchRoute()
  const tabOrder = useAuxTabOrder()
  const extensionTabs = useExtensionAuxTabs()
  const extensionTabByKey = useMemo(
    () => new Map(extensionTabs.map((tab) => [tab.key, tab] as const)),
    [extensionTabs]
  )
  const visible =
    restored &&
    !isOpen &&
    isConversations &&
    activeFolderId != null &&
    !isChatMode
  const { tabLabel, tabIcon } = useAuxTabMetadata(visible, extensionTabByKey)
  if (!visible) return null

  const tabs = visibleAuxTabOrder(
    tabOrder,
    extensionTabs.map((tab) => tab.key)
  )
  return (
    // The rail and the open panel share the same right edge and chrome height.
    <aside className="ms-[var(--island-gap)] flex w-[calc(3rem_-_var(--island-gap))] shrink-0 flex-col select-none">
      <div data-tauri-drag-region className="h-10 shrink-0" />
      <Island className="flex min-h-0 flex-1 flex-col">
        <div
          data-aux-collapsed-rail
          className="flex min-h-0 flex-1 flex-col items-center gap-1 overflow-y-auto py-1"
        >
          {tabs.map((tab) => {
            const label = tabLabel(tab)
            return (
              <button
                key={tab}
                type="button"
                title={label}
                aria-label={label}
                onClick={() => openTab(tab)}
                className={AUX_RAIL_TRIGGER_CLASS}
              >
                {tabIcon(tab, "size-4")}
              </button>
            )
          })}
        </div>
      </Island>
    </aside>
  )
}
